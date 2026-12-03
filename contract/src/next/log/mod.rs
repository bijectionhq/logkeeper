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

pub mod ideal;
pub mod identity;
pub use identity::{IdentitySignature, IdentitySigner, IdentityVerifier};
pub use keys::{Signer, verify_signature};
pub use reference::{MemoryLog, MemoryLogWorld};

/// The format of segment geneses and head values this build writes and
/// reads (L8). A keeper refuses a format it does not know.
pub const LOG_FORMAT: u16 = 12;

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

/// One member of a segment, with the zone its certificate names. A member
/// signs its fence replies ([`SignedFenced`]) with its CA-bound identity
/// key, so the genesis names no key: a fence certificate is checked against
/// the genesis's members and the cell CA ([`identity`]).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Member {
    pub keeper: KeeperId,
    pub zone: String,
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
    /// every wake. `basis` is the root's [`RootBasis`], so a keeper and a
    /// verifier check the root's `through` and `chain` from the genesis
    /// alone.
    Root {
        digest: [u8; 32],
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
    },
    /// A sealed segment with its recorded end: `base = end + 1`. Its members
    /// let a reader of the old segment find it. `chain` is the predecessor's
    /// chain digest at `end`, and `seal` the predecessor writer's signature
    /// of the batch that ends at `end` (`None` only for an empty
    /// predecessor, whose `end` is its `base − 1`): `E` is bound to what
    /// the old writer signed, so the new writer can check it (step 0).
    /// `fence` is the quorum's signed fence replies: `end` is their max
    /// `accepted` and `chain` its chain, so `E` is bound to what the
    /// keepers held (SPEC r4 §7.1 step 6). `base` is the old segment's
    /// base, so a reader without the old genesis (a keeper checking a
    /// successor) knows its floor `base − 1 ≤ end`.
    ///
    /// `checkpoint` is the newest flush root of the old segment the sealer
    /// named (`Next::Hot.checkpoint`), with the old `segment_key` bound to
    /// `id` ([`Checkpoint::holds`]): a checked root a walk may stop at.
    Segment {
        id: SegmentId,
        base: Lsn,
        end: Lsn,
        members: Vec<Member>,
        chain: Digest32,
        seal: Option<BatchSeal>,
        fence: FenceCertificate,
        checkpoint: Option<Box<Checkpoint>>,
    },
}

/// A flush root of a sealed segment carried by its successor's link
/// (`Predecessor::Segment.checkpoint`): the [`DurableRoot`], and the old
/// segment's `segment_key` with its genesis digest, enough to recompute
/// the old id ([`SegmentGenesis::id`] is `SHA-256(tag ‖ segment_key ‖
/// SHA-256(genesis bytes))`), so the key is bound to the id without the old
/// genesis. Keepers check it when they create the new genesis (it is part
/// of [`SegmentGenesis::well_formed`]).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Checkpoint {
    pub root: DurableRoot,
    pub segment_key: [u8; 32],
    pub genesis_digest: [u8; 32],
}

impl Checkpoint {
    /// The checkpoint `root` of the segment `genesis`.
    pub fn of(root: DurableRoot, genesis: &SegmentGenesis) -> Self {
        Self {
            root,
            segment_key: genesis.segment_key,
            genesis_digest: genesis.digest(),
        }
    }

    /// Whether it holds for the link to segment `id` (base `base`,
    /// recorded end `end`): the key and digest recompute `id`, `root.through
    /// ≤ end`, and the root checks under that key
    /// ([`DurableRoot::check_under`]).
    pub fn holds(&self, id: SegmentId, base: Lsn, end: Lsn) -> bool {
        segment_id(&self.segment_key, &self.genesis_digest) == id
            && self.root.through <= end
            && self
                .root
                .check_under(id, base, &self.segment_key, None)
                .is_ok()
    }

    /// Canonical bytes: the durable root, segment key 32, genesis digest 32.
    pub fn put(&self, out: &mut Vec<u8>) {
        self.root.put(out);
        out.extend_from_slice(&self.segment_key);
        out.extend_from_slice(&self.genesis_digest);
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        Some(Self {
            root: DurableRoot::read(input)?,
            segment_key: input.array()?,
            genesis_digest: input.array()?,
        })
    }
}

/// A segment id from its key and genesis digest: the first 16 bytes of
/// `SHA-256("logkeeper/segment/vN\0" ‖ segment_key ‖ genesis digest)`.
pub fn segment_id(segment_key: &[u8; 32], genesis_digest: &[u8; 32]) -> SegmentId {
    let mut hasher = Sha256::new();
    hasher.update(SEGMENT_TAG);
    hasher.update(segment_key);
    hasher.update(genesis_digest);
    let digest = hasher.finalize();
    let mut id = [0; 16];
    id.copy_from_slice(&digest[..16]);
    SegmentId(u128::from_be_bytes(id))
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

const SEGMENT_TAG: &[u8] = b"logkeeper/segment/v16\0";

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
    /// Empty | 1 digest 32 bytes, through u64, chain 32 bytes, root basis
    /// ([`RootBasis::put`]) | 2 id u128,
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
                basis,
            } => {
                out.push(1);
                out.extend_from_slice(digest);
                out.extend_from_slice(&through.0.to_be_bytes());
                out.extend_from_slice(chain);
                basis.put(&mut out);
            }
            Predecessor::Segment {
                id,
                base,
                end,
                members,
                chain,
                seal,
                fence,
                checkpoint,
            } => {
                out.push(2);
                out.extend_from_slice(&id.0.to_be_bytes());
                out.extend_from_slice(&base.0.to_be_bytes());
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
                match checkpoint {
                    None => out.push(0),
                    Some(checkpoint) => {
                        out.push(1);
                        checkpoint.put(&mut out);
                    }
                }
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
        Self::read_at(input, 0)
    }

    /// [`SegmentGenesis::read`] nested `depth` bases deep (a genesis inside
    /// a [`RootBasis::Lost`]): a `Predecessor::Root` basis reads one deeper,
    /// so decoding stops at [`MAX_REROOT_DEPTH`].
    pub(crate) fn read_at(input: &mut Cursor<'_>, depth: usize) -> Option<Self> {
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
                    basis: RootBasis::read(input, depth)?,
                },
                2 => Predecessor::Segment {
                    id: SegmentId(input.u128()?),
                    base: Lsn(input.u64()?),
                    end: Lsn(input.u64()?),
                    members: input.members()?,
                    chain: input.array()?,
                    seal: match input.u8()? {
                        0 => None,
                        1 => Some(BatchSeal::read(input)?),
                        _ => return None,
                    },
                    fence: FenceCertificate::read(input)?,
                    checkpoint: match input.u8()? {
                        0 => None,
                        1 => Some(Box::new(Checkpoint::read(input)?)),
                        _ => return None,
                    },
                },
                _ => return None,
            },
            members: input.members()?,
            masking_base: Lsn(input.u64()?),
            nonce: input.u128()?,
        })
    }

    /// The segment's id: [`segment_id`] of its `segment_key` and
    /// [`SegmentGenesis::digest`].
    pub fn id(&self) -> SegmentId {
        segment_id(&self.segment_key, &self.digest())
    }

    /// `SHA-256` of the genesis's canonical bytes.
    pub fn digest(&self) -> [u8; 32] {
        Sha256::digest(self.bytes()).into()
    }

    /// The shape keepers check (SPEC r4 §2.1, Q6(d)): a known format,
    /// `base ≥ 1`, exactly three members in three distinct, named zones,
    /// distinct keepers, and a predecessor that ends at `base − 1` (with a
    /// checkpoint that holds, [`Checkpoint::holds`]).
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
                id,
                base,
                end,
                members,
                seal,
                checkpoint,
                ..
            } => {
                // Contiguous: the old segment held `(base − 1 .. end]`, and
                // only an empty one (`end = base − 1`) has no seal. A
                // checkpoint holds for the old segment.
                checkpoint.as_ref().is_none_or(|c| c.holds(*id, *base, *end))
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
const DURABLE_TAG: &[u8] = b"logkeeper/durable/v1\0";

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
    chain_link(previous, &leaf_digest(record))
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

    /// The message of a durable seal ([`DurableRoot::seal`], from
    /// `LogApi::durable_seal`): the same fields under its own context,
    /// `"logkeeper/durable/v1\0" ‖ segment u128 ‖ last u64 ‖ chain 32 bytes
    /// ‖ commit u64`, so a batch or beacon seal never passes as one, nor one
    /// as a batch seal.
    pub fn durable_message(segment: SegmentId, last: Lsn, chain: &Digest32, commit: Lsn) -> Vec<u8> {
        let mut out = DURABLE_TAG.to_vec();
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

/// The context of a fence reply's identity signature.
pub const FENCED_CONTEXT: &[u8] = b"logkeeper/fenced/v1\0";

/// One keeper's signed fence reply: it is fenced for `segment`, and holds
/// `(base .. accepted]` with chain digest `chain` at `accepted`, as its
/// clock read `at_ms` (ms since the Unix epoch) when it signed. Signed with
/// the keeper's CA-bound identity key ([`IdentitySigner`]) over
/// `FENCED_CONTEXT ‖ canonical(Fenced)`; the signature carries the signer's
/// certificate chain, so a verifier needs only the cell's trust anchors,
/// and a renewed certificate leaves old replies valid: the chain is judged
/// at `at_ms`, the keeper-witnessed signing time.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SignedFenced {
    pub keeper: KeeperId,
    pub accepted: Lsn,
    pub chain: Digest32,
    pub at_ms: u64,
    pub signature: identity::IdentitySignature,
}

impl SignedFenced {
    /// `canonical(Fenced)`: segment u128 ‖ keeper u128 ‖ accepted u64 ‖
    /// chain 32 bytes ‖ at_ms u64. The signature covers
    /// `FENCED_CONTEXT ‖` these bytes.
    pub fn message(
        segment: SegmentId,
        keeper: KeeperId,
        accepted: Lsn,
        chain: &Digest32,
        at_ms: u64,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + 16 + 8 + 32 + 8);
        out.extend_from_slice(&segment.0.to_be_bytes());
        out.extend_from_slice(&keeper.0.to_be_bytes());
        out.extend_from_slice(&accepted.0.to_be_bytes());
        out.extend_from_slice(chain);
        out.extend_from_slice(&at_ms.to_be_bytes());
        out
    }

    /// `signer`'s signed reply.
    pub fn sign(
        signer: &dyn IdentitySigner,
        segment: SegmentId,
        accepted: Lsn,
        chain: Digest32,
        at_ms: u64,
    ) -> std::io::Result<Self> {
        let keeper = signer.keeper();
        let message = Self::message(segment, keeper, accepted, &chain, at_ms);
        Ok(Self {
            keeper,
            accepted,
            chain,
            at_ms,
            signature: signer.sign_identity(FENCED_CONTEXT, &message)?,
        })
    }

    /// Whether the reply is `keeper`'s for `segment`, under a certificate
    /// that chains to the cell CA and was valid at `at_ms`.
    pub fn verifies(&self, segment: SegmentId, verifier: &dyn IdentityVerifier) -> bool {
        let message = Self::message(segment, self.keeper, self.accepted, &self.chain, self.at_ms);
        verifier.verify_identity(self.keeper, self.at_ms, FENCED_CONTEXT, &message, &self.signature)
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
    /// chain 32 bytes, at_ms u64, the identity signature
    /// ([`identity::IdentitySignature::put`]: its certificate chain, scheme
    /// and signature).
    pub fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::try_from(self.replies.len()).unwrap_or(u8::MAX));
        for reply in self.replies.iter().take(usize::from(u8::MAX)) {
            out.extend_from_slice(&reply.keeper.0.to_be_bytes());
            out.extend_from_slice(&reply.accepted.0.to_be_bytes());
            out.extend_from_slice(&reply.chain);
            out.extend_from_slice(&reply.at_ms.to_be_bytes());
            reply.signature.put(out);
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
                    at_ms: input.u64()?,
                    signature: {
                        let (signature, rest) = identity::IdentitySignature::take(input.0)?;
                        input.0 = rest;
                        signature
                    },
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { replies })
    }

    /// Checks every reply against `segment`'s genesis: each from a distinct
    /// member, signed by its CA-bound identity (`verifier`), its chain the segment's base chain
    /// when it holds nothing. Returns the max `accepted` and its chain
    /// (the floor and base chain when there is no reply), and whether the
    /// replies form a quorum. `InvalidFence` if any check fails or two
    /// replies at the max disagree on the chain.
    pub fn check(
        &self,
        segment: &SegmentRef,
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<(Lsn, Digest32, bool)> {
        self.check_for(
            segment.id,
            segment.genesis.floor(),
            &segment.genesis.members,
            verifier,
        )
    }

    /// [`FenceCertificate::check`] for the segment `id` whose genesis has
    /// floor `floor` (`base − 1`) and members `members`.
    pub fn check_for(
        &self,
        id: SegmentId,
        floor: Lsn,
        members: &[Member],
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<(Lsn, Digest32, bool)> {
        let base_chain = chain_base(id);
        let mut seen = std::collections::BTreeSet::new();
        let mut end = (floor, base_chain);
        for reply in &self.replies {
            if !members.iter().any(|m| m.keeper == reply.keeper)
                || !seen.insert(reply.keeper)
                || reply.accepted < floor
                || (reply.accepted == floor && reply.chain != base_chain)
                || !reply.verifies(id, verifier)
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
    pub fn admits(
        &self,
        segment: &SegmentRef,
        end: Lsn,
        chain: &Digest32,
        lost: bool,
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<()> {
        self.admits_for(
            segment.id,
            segment.genesis.floor(),
            &segment.genesis.members,
            end,
            chain,
            lost,
            verifier,
        )
    }

    /// [`FenceCertificate::admits`] for the segment `id` with floor `floor`
    /// and members `members`.
    #[allow(clippy::too_many_arguments)]
    pub fn admits_for(
        &self,
        id: SegmentId,
        floor: Lsn,
        members: &[Member],
        end: Lsn,
        chain: &Digest32,
        lost: bool,
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<()> {
        let (max, at, quorum) = self.check_for(id, floor, members, verifier)?;
        let ok = if lost {
            // A loss is declared only when no quorum answered: a quorum
            // certificate always binds `E` to its max.
            !quorum && end == floor && *chain == chain_base(id)
        } else {
            quorum && end == max && *chain == at
        };
        if ok {
            Ok(())
        } else {
            Err(LogError::InvalidFence)
        }
    }

    /// The recovered end and its chain, unchecked: the max `accepted`.
    pub fn end(&self) -> Option<(Lsn, Digest32)> {
        self.replies
            .iter()
            .max_by_key(|r| r.accepted)
            .map(|r| (r.accepted, r.chain))
    }
}

/// Most nested re-roots a [`RootBasis`] decodes.
pub const MAX_REROOT_DEPTH: usize = 256;

/// What a root is exact over, visible to Logkeeper beside the opaque root
/// bytes: carried by `Head::Cold`, `Head::End`, `adopt` and
/// `Predecessor::Root`, and built by `seal`. There is no "absent" basis:
/// every root names one, and every reader checks it ([`RootBasis::check`])
/// against the root's `through` and `chain` before it acts on the root,
/// because the register's CAS cannot inspect values. A head stripped of its
/// basis therefore fails.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RootBasis {
    /// `create`'s empty root only: `through = 0` and [`EMPTY_CHAIN`].
    Empty,
    /// A seal from `Hot` (a park, or an end that is not a declared loss):
    /// the sealed segment (its id, its `base` and its members, as its
    /// genesis names them), its recorded end and the seal's fence
    /// certificate, which must be a **quorum**'s. The root's `through` is
    /// `end` and its `chain` the certificate's chain there. The genesis is
    /// not carried, so a basis never nests the history's earlier roots; a
    /// reader holding the genesis checks id, base and members against it
    /// ([`RootBasis::names`]).
    Segment {
        segment: SegmentId,
        base: Lsn,
        members: Vec<Member>,
        end: Lsn,
        certificate: FenceCertificate,
    },
    /// A declared loss (`End{lost: true}`, and a successor `adopt`ing it):
    /// the lost segment's genesis, a **minority** fence certificate of it,
    /// the operator's [`LossEvidence`], which must cover a lost quorum of
    /// its members, and the newest durable flush root of the segment, if
    /// any. The only place a minority certificate is admissible.
    ///
    /// Nothing is recovered from keepers. With `durable`, the root's
    /// `through` is `durable.through` and its chain `durable.chain`, proved
    /// by the segment writer's [`BatchSeal`] under the genesis's
    /// `segment_key` ([`DurableRoot`]): no surviving keeper is needed.
    /// Without it, `through = base − 1` with the segment's base chain.
    /// Acknowledged writes above the newest durable root are lost.
    ///
    /// The genesis is carried (unlike `Segment`'s id, base and members) so
    /// the seal's key is bound to the segment id by any reader of the
    /// basis alone. It nests at most its own predecessor's basis (a
    /// `Predecessor::Root`), decoded under [`MAX_REROOT_DEPTH`].
    Lost {
        genesis: Box<SegmentGenesis>,
        certificate: FenceCertificate,
        evidence: LossEvidence,
        durable: Option<DurableRoot>,
    },
    /// A `Cold → Cold` re-root (a catalog-only fold, a cold restore) of the
    /// previous root `R`, folding at least one leaf.
    Reroot { prev: Box<RootPrev> },
    /// A fork's root, `adopt`ed by the child: `parent` is the parent
    /// database, `from` the parent root the child reads (a checked root, or
    /// an awake parent's fresh flush root, so a fork never parks its
    /// parent), and `cap` the cut: `cap ≤ from`'s `through`, and the
    /// child's `through` is `cap`. The child's image is that root filtered
    /// at read time to positions `≤ cap` (RTDB's; its `read_floor` is
    /// RTDB's too, not checked here). A fork carries no leaves.
    ///
    /// The child's `chain` at `cap` is checked against the root's chain only
    /// when `cap` is the root's `through`; below it, no leaves name the
    /// chain at `cap`, so the basis cannot check it. Nothing rests on it
    /// there: a proof of an inherited record (`p ≤ cap`) anchors on the
    /// parent root's chain at its `through`, not on the child's.
    Fork {
        parent: DbRef,
        from: ForkFrom,
        cap: Lsn,
    },
    /// A flush root's own basis ([`FlushBasis`]): what RTDB stores in each
    /// flush root object, so a proof can continue below a checkpoint.
    Flush(Box<FlushBasis>),
}

/// Most `Predecessor::Segment` links a [`ForkFrom::Flush`] continuity walk
/// follows from the flushing segment to its prior root: the bound of
/// successor floors' walks. Past it, `ChainTooLong`.
pub const MAX_FORK_WALK: usize = 16;

/// The continuity of a flushing segment of database `db` with its nearest
/// checked root (a [`ForkFrom::Flush`]'s, a [`FlushBasis`]'s): following
/// `Predecessor::Segment` links from `segment` (each link's quorum
/// certificate admitting its `end` and chain; `walk` holds the older
/// geneses, newest first, each of `db`), to the nearest link carrying a
/// [`Checkpoint`] (`prior` is then `None`) or a `Predecessor::Root` equal
/// to `prior` (which carries no leaves and checks on its own basis). At
/// most [`MAX_FORK_WALK`] links (`ChainTooLong`); `InvalidBasis` on any
/// mismatch, `InvalidFence` for a link certificate.
fn flush_continues(
    db: &DbRef,
    segment: &SegmentGenesis,
    walk: &[SegmentGenesis],
    prior: Option<&RootPrev>,
    verifier: &dyn IdentityVerifier,
) -> LogResult<()> {
    let parent = db;
    if walk.len() > MAX_FORK_WALK {
        return Err(LogError::chain_too_long(walk.len()));
    }
    if segment.db != *parent
        || !segment.well_formed()
        || prior.as_ref().is_some_and(|p| !p.leaves.is_empty())
    {
        return Err(LogError::InvalidBasis);
    }
    let mut current: &SegmentGenesis = segment;
    let mut links = 0;
    loop {
        match &current.predecessor {
            Predecessor::Root {
                digest,
                through,
                chain,
                basis,
            } => {
                let Some(prior) = prior else {
                    return Err(LogError::InvalidBasis);
                };
                if links != walk.len()
                    || *digest != prior.root
                    || *through != prior.through
                    || *chain != prior.chain
                    || *basis != prior.basis
                {
                    return Err(LogError::InvalidBasis);
                }
                return prior.basis.check(prior.through, &prior.chain, verifier);
            }
            Predecessor::Segment {
                id,
                base,
                end,
                members,
                chain,
                fence,
                checkpoint,
                ..
            } => {
                links += 1;
                if links > MAX_FORK_WALK {
                    return Err(LogError::chain_too_long(links));
                }
                if base.0 == 0 {
                    return Err(LogError::InvalidBasis);
                }
                fence.admits_for(*id, Lsn(base.0 - 1), members, *end, chain, false, verifier)?;
                // The nearest checkpoint is a checked root: the
                // walk ends here (`current` is well formed, so
                // the checkpoint holds for this link).
                if checkpoint.is_some() {
                    return if links - 1 == walk.len() && prior.is_none() {
                        Ok(())
                    } else {
                        Err(LogError::InvalidBasis)
                    };
                }
                let Some(genesis) = walk.get(links - 1) else {
                    return Err(LogError::InvalidBasis);
                };
                if genesis.id() != *id
                    || genesis.base != *base
                    || genesis.members != *members
                    || genesis.db != *parent
                    || !genesis.well_formed()
                {
                    return Err(LogError::InvalidBasis);
                }
                current = genesis;
            }
            Predecessor::Empty => return Err(LogError::InvalidBasis),
        }
    }
}

/// The basis a flush root carries (RTDB writes it into every flush root
/// object; [`FetchedRoot::basis`] returns it): the root is the flushing
/// Hot segment's state at its `through`, proved by the segment writer's
/// durable seal there ([`BatchSeal::durable_message`]: `seal.last =
/// through`, `seal.chain` the chain there, `commit ≥ through`, under
/// `segment.segment_key`, `base ≤ through`), and the segment is
/// continuous with its database's nearest checked root, as for
/// [`ForkFrom::Flush`] ([`flush_continues`]): `walk` and `prior` name the
/// way there, ending at a [`Checkpoint`] (`prior: None`) or a root. It
/// carries no root digest, so a root object can hold its own basis. A
/// proof walking down a database's history continues from it: to `prior`'s
/// basis, or, at a checkpoint, to that checkpoint root's own `FlushBasis`
/// (fetched by digest).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FlushBasis {
    pub segment: Box<SegmentGenesis>,
    pub seal: BatchSeal,
    pub walk: Vec<SegmentGenesis>,
    pub prior: Option<Box<RootPrev>>,
}

impl FlushBasis {
    /// Whether a flush root may claim `through` with `chain` on this basis
    /// (`InvalidBasis`, or the continuity's errors).
    pub fn check(&self, through: Lsn, chain: &Digest32, verifier: &dyn IdentityVerifier) -> LogResult<()> {
        let seal = &self.seal;
        let segment = &self.segment;
        let sealed = segment.base <= through
            && seal.last == through
            && seal.chain == *chain
            && seal.commit >= through
            && keys::verify_signature(
                &segment.segment_key,
                &BatchSeal::durable_message(segment.id(), seal.last, &seal.chain, seal.commit),
                &seal.signature.0,
            );
        if !sealed {
            return Err(LogError::InvalidBasis);
        }
        flush_continues(&segment.db, segment, &self.walk, self.prior.as_deref(), verifier)
    }

    /// The checkpoint the continuity ends at, with the id of the segment it
    /// is a root of: the last walk genesis's (or the segment's) link, when
    /// `prior` is `None`.
    pub fn checkpoint(&self) -> Option<(SegmentId, &Checkpoint)> {
        if self.prior.is_some() {
            return None;
        }
        match &self.walk.last().unwrap_or(&self.segment).predecessor {
            Predecessor::Segment {
                id,
                checkpoint: Some(checkpoint),
                ..
            } => Some((*id, checkpoint)),
            _ => None,
        }
    }

    /// Canonical bytes: the segment's genesis (u32 length and bytes), the
    /// seal ([`BatchSeal::put`]), the walk (u8 count, each u32 length and
    /// genesis bytes), the prior root (u8 0, or 1 and a previous root).
    fn put(&self, out: &mut Vec<u8>) {
        put_bytes(out, &self.segment.bytes());
        self.seal.put(out);
        out.push(u8::try_from(self.walk.len()).unwrap_or(u8::MAX));
        for genesis in self.walk.iter().take(usize::from(u8::MAX)) {
            put_bytes(out, &genesis.bytes());
        }
        match &self.prior {
            None => out.push(0),
            Some(prior) => {
                out.push(1);
                prior.put(out);
            }
        }
    }

    fn read(input: &mut Cursor<'_>, depth: usize) -> Option<Self> {
        let genesis = |input: &mut Cursor<'_>| {
            let len = input.u32()? as usize;
            let mut inner = Cursor(input.take(len)?);
            let genesis = SegmentGenesis::read_at(&mut inner, depth + 1)?;
            inner.0.is_empty().then_some(genesis)
        };
        let segment = Box::new(genesis(input)?);
        let seal = BatchSeal::read(input)?;
        let count = usize::from(input.u8()?);
        let walk = (0..count).map(|_| genesis(input)).collect::<Option<_>>()?;
        let prior = match input.u8()? {
            0 => None,
            1 => Some(Box::new(RootPrev::read(input, depth)?)),
            _ => return None,
        };
        Some(Self {
            segment,
            seal,
            walk,
            prior,
        })
    }
}

/// The parent root a [`RootBasis::Fork`] reads.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ForkFrom {
    /// A root Logkeeper already checked (a parked or ended parent's, or
    /// one a predecessor link names): its own basis must hold, and it
    /// carries no leaves.
    Root(Box<RootPrev>),
    /// An awake parent's fresh flush root `F`, proved by the parent's Hot
    /// segment: `durable` checks under `segment` ([`DurableRoot::check`]),
    /// `segment.db` is the fork's `parent`, and `segment` is continuous
    /// with the parent's nearest checked root. Following `Predecessor::Segment`
    /// links from `segment` (each link's quorum fence certificate admitting
    /// its `end` and chain; `walk` holds the older geneses, newest first,
    /// each the previous link's by id, base, members and the parent's db),
    /// the walk ends at the first link that carries a [`Checkpoint`] (a
    /// root the keepers checked when they created the genesis: `prior` is
    /// then `None` and the walk holds no genesis past that link), or else
    /// at a `Predecessor::Root` equal to `prior`'s digest, `through`, chain
    /// and basis (`prior` checks on its own basis and carries no leaves).
    /// At most [`MAX_FORK_WALK`] links (`ChainTooLong`).
    Flush {
        durable: DurableRoot,
        segment: Box<SegmentGenesis>,
        walk: Vec<SegmentGenesis>,
        prior: Option<Box<RootPrev>>,
    },
}

impl ForkFrom {
    /// The root's `through` and its chain there.
    pub fn at(&self) -> (Lsn, Digest32) {
        match self {
            ForkFrom::Root(prev) => (prev.through, prev.chain),
            ForkFrom::Flush { durable, .. } => (durable.through, durable.chain),
        }
    }

    /// Whether the root holds for a fork of `parent` (module docs of each
    /// variant): `InvalidBasis` on any mismatch, `InvalidFence` for a link
    /// whose certificate does not admit it, `ChainTooLong` past
    /// [`MAX_FORK_WALK`] links, or the prior root's own basis error.
    pub fn check(&self, parent: &DbRef, verifier: &dyn IdentityVerifier) -> LogResult<()> {
        match self {
            ForkFrom::Root(prev) => {
                if !prev.leaves.is_empty() {
                    return Err(LogError::InvalidBasis);
                }
                prev.basis.check(prev.through, &prev.chain, verifier)
            }
            ForkFrom::Flush {
                durable,
                segment,
                walk,
                prior,
            } => {
                durable.check(segment)?;
                flush_continues(parent, segment, walk, prior.as_deref(), verifier)
            }
        }
    }

    /// Canonical bytes: u8 0 `Root` and a previous root; u8 1 `Flush`: the
    /// durable root ([`DurableRoot::put`]), the segment's genesis (u32
    /// length, [`SegmentGenesis::bytes`]), the walk (u8 count, each u32
    /// length and genesis bytes), the prior root (u8 0, or 1 and a previous
    /// root).
    fn put(&self, out: &mut Vec<u8>) {
        match self {
            ForkFrom::Root(prev) => {
                out.push(0);
                prev.put(out);
            }
            ForkFrom::Flush {
                durable,
                segment,
                walk,
                prior,
            } => {
                out.push(1);
                durable.put(out);
                put_bytes(out, &segment.bytes());
                out.push(u8::try_from(walk.len()).unwrap_or(u8::MAX));
                for genesis in walk.iter().take(usize::from(u8::MAX)) {
                    put_bytes(out, &genesis.bytes());
                }
                match prior {
                    None => out.push(0),
                    Some(prior) => {
                        out.push(1);
                        prior.put(out);
                    }
                }
            }
        }
    }

    fn read(input: &mut Cursor<'_>, depth: usize) -> Option<Self> {
        let genesis = |input: &mut Cursor<'_>| {
            let len = input.u32()? as usize;
            let mut inner = Cursor(input.take(len)?);
            let genesis = SegmentGenesis::read_at(&mut inner, depth + 1)?;
            inner.0.is_empty().then_some(genesis)
        };
        match input.u8()? {
            0 => Some(ForkFrom::Root(Box::new(RootPrev::read(input, depth)?))),
            1 => {
                let durable = DurableRoot::read(input)?;
                let segment = Box::new(genesis(input)?);
                let count = usize::from(input.u8()?);
                let walk = (0..count).map(|_| genesis(input)).collect::<Option<_>>()?;
                Some(ForkFrom::Flush {
                    durable,
                    segment,
                    walk,
                    prior: match input.u8()? {
                        0 => None,
                        1 => Some(Box::new(RootPrev::read(input, depth)?)),
                        _ => return None,
                    },
                })
            }
            _ => None,
        }
    }
}

/// A previous root ([`RootBasis::Reroot`], [`RootBasis::Fork`]) and the
/// leaves folded on top of it: the new root's `through` is `prev.through +
/// leaves.len()` and its chain `chain_fold_leaves(prev.chain, leaves)`. So
/// a buggy restore can only add records on top of `R`, never rewrite it.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RootPrev {
    /// [`root_digest`] of `R`'s reference bytes.
    pub root: [u8; 32],
    /// `R`'s `through` and its chain there.
    pub through: Lsn,
    pub chain: Digest32,
    /// `R`'s own basis: its fence certificate, or its own `prev`.
    pub basis: RootBasis,
    /// The leaf digests ([`leaf_digest`]) of the folded records,
    /// `R.through + 1` on, in order.
    pub leaves: Vec<Digest32>,
}

impl RootPrev {
    /// `prev` checks on its own basis, and `through` and `chain` are its
    /// own with the leaves folded on.
    fn continues_to(
        &self,
        through: Lsn,
        chain: &Digest32,
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<()> {
        self.basis.check(self.through, &self.chain, verifier)?;
        let folded = u64::try_from(self.leaves.len()).ok();
        let continues = folded.and_then(|n| self.through.0.checked_add(n)) == Some(through.0)
            && chain_fold_leaves(self.chain, &self.leaves) == *chain;
        if continues {
            Ok(())
        } else {
            Err(LogError::InvalidBasis)
        }
    }
}

impl RootPrev {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.root);
        out.extend_from_slice(&self.through.0.to_be_bytes());
        out.extend_from_slice(&self.chain);
        self.basis.put(out);
        out.extend_from_slice(
            &u32::try_from(self.leaves.len())
                .unwrap_or(u32::MAX)
                .to_be_bytes(),
        );
        for leaf in &self.leaves {
            out.extend_from_slice(leaf);
        }
    }

    fn read(input: &mut Cursor<'_>, depth: usize) -> Option<Self> {
        let root = input.array()?;
        let through = Lsn(input.u64()?);
        let chain = input.array()?;
        let basis = RootBasis::read(input, depth + 1)?;
        let count = input.u32()? as usize;
        if count > input.0.len() / 32 {
            return None;
        }
        let leaves = (0..count).map(|_| input.array()).collect::<Option<_>>()?;
        Some(Self {
            root,
            through,
            chain,
            basis,
            leaves,
        })
    }
}

/// The chain digest after `leaves`, laid in order after `start`.
pub fn chain_fold_leaves(start: Digest32, leaves: &[Digest32]) -> Digest32 {
    leaves
        .iter()
        .fold(start, |chain, leaf| chain_link(&chain, leaf))
}

/// The chain digest at `p` from the one at `p − 1` and the leaf at `p`:
/// `SHA-256(chain(p − 1) ‖ leaf)`.
pub fn chain_link(previous: &Digest32, leaf: &Digest32) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update(previous);
    hasher.update(leaf);
    hasher.finalize().into()
}

impl RootBasis {
    /// Whether a root may claim `through` with `chain` on this basis:
    /// - `Empty`: `through = 0` and [`EMPTY_CHAIN`] (`InvalidBasis`);
    /// - `Segment`: a quorum certificate admits `end` and `chain`, and
    ///   `through = end` (`InvalidFence`); never the loss rule;
    /// - `Lost`: the evidence covers a lost quorum of the members
    ///   (`UnprovenLoss`), the certificate is a valid minority's
    ///   (`InvalidFence`), and either `durable` is absent and `through =
    ///   base − 1` with the base chain (`InvalidFence`), or `through` and
    ///   `chain` are `durable`'s and [`DurableRoot::check`] under the
    ///   genesis (`InvalidBasis`), and no certificate reply at exactly
    ///   `through` holds another chain (`InvalidFence`);
    /// - `Reroot`: `prev` checks on its own basis, at least one leaf, and
    ///   `through`, `chain` are `prev`'s with the leaves folded on;
    /// - `Fork`: `from` checks ([`ForkFrom::check`]), `cap ≤` its
    ///   `through`, `through = cap`, and `chain` is its chain when `cap` is
    ///   its `through` (`InvalidBasis`).
    pub fn check(
        &self,
        through: Lsn,
        chain: &Digest32,
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<()> {
        match self {
            RootBasis::Empty => {
                if through.0 == 0 && *chain == EMPTY_CHAIN {
                    Ok(())
                } else {
                    Err(LogError::InvalidBasis)
                }
            }
            RootBasis::Segment {
                segment,
                base,
                members,
                end,
                certificate,
            } => {
                if through != *end || base.0 == 0 {
                    return Err(LogError::InvalidFence);
                }
                certificate.admits_for(
                    *segment,
                    Lsn(base.0 - 1),
                    members,
                    *end,
                    chain,
                    false,
                    verifier,
                )
            }
            RootBasis::Lost {
                genesis,
                certificate,
                evidence,
                durable,
            } => {
                let members = &genesis.members;
                if !evidence.covers(members) {
                    return Err(LogError::UnprovenLoss);
                }
                if genesis.base.0 == 0 {
                    return Err(LogError::InvalidFence);
                }
                let (segment, floor) = (genesis.id(), genesis.floor());
                let Some(durable) = durable else {
                    if through != floor {
                        return Err(LogError::InvalidFence);
                    }
                    return certificate
                        .admits_for(segment, floor, members, floor, chain, true, verifier);
                };
                if through != durable.through || *chain != durable.chain {
                    return Err(LogError::InvalidBasis);
                }
                durable.check(genesis)?;
                // Still a minority's: a loss is declared only when no
                // quorum answered.
                let (_, _, quorum) = certificate.check_for(segment, floor, members, verifier)?;
                // A reply carries its keeper's chain at its own `accepted`
                // only: one at exactly `through` must agree with the
                // writer's seal. Replies above or below `through` carry no
                // chain at `through` and cannot be cross-checked.
                let disagrees = certificate
                    .replies
                    .iter()
                    .any(|r| r.accepted == through && r.chain != *chain);
                if quorum || disagrees {
                    return Err(LogError::InvalidFence);
                }
                Ok(())
            }
            RootBasis::Reroot { prev } => {
                if prev.leaves.is_empty() {
                    return Err(LogError::InvalidBasis);
                }
                prev.continues_to(through, chain, verifier)
            }
            RootBasis::Fork { parent, from, cap } => {
                let (at, at_chain) = from.at();
                if *cap > at || through != *cap || (*cap == at && *chain != at_chain) {
                    return Err(LogError::InvalidBasis);
                }
                from.check(parent, verifier)
            }
            RootBasis::Flush(flush) => flush.check(through, chain, verifier),
        }
    }

    /// Whether this is a declared loss's basis.
    pub fn is_lost(&self) -> bool {
        matches!(self, RootBasis::Lost { .. })
    }

    /// The basis of a seal that fenced `segment` and recorded `end` with
    /// `certificate`.
    pub fn sealed(segment: &SegmentRef, end: Lsn, certificate: FenceCertificate) -> Self {
        RootBasis::Segment {
            segment: segment.id,
            base: segment.genesis.base,
            members: segment.genesis.members.clone(),
            end,
            certificate,
        }
    }

    /// Whether a `Segment` or `Lost` basis names `genesis`: a `Segment`'s
    /// id, base and members, a `Lost` one's whole genesis. `false` for
    /// other bases.
    pub fn names(&self, genesis: &SegmentGenesis) -> bool {
        match self {
            RootBasis::Segment {
                segment,
                base,
                members,
                ..
            } => *segment == genesis.id() && *base == genesis.base && *members == genesis.members,
            RootBasis::Lost { genesis: lost, .. } => **lost == *genesis,
            _ => false,
        }
    }

    /// The basis of a declared loss of `segment`: a minority `certificate`,
    /// the operator's `evidence` and the newest durable root, if any.
    pub fn lost(
        segment: &SegmentRef,
        certificate: FenceCertificate,
        evidence: LossEvidence,
        durable: Option<DurableRoot>,
    ) -> Self {
        RootBasis::Lost {
            genesis: Box::new(segment.genesis.clone()),
            certificate,
            evidence,
            durable,
        }
    }

    /// The segment a `Segment` or `Lost` basis sealed, and the end it
    /// recorded there: a `Segment`'s `end`; a `Lost` one's durable
    /// `through`, or `base − 1` without a durable root.
    pub fn sealed_at(&self) -> Option<(SegmentId, Lsn)> {
        match self {
            RootBasis::Segment { segment, end, .. } => Some((*segment, *end)),
            RootBasis::Lost {
                genesis, durable, ..
            } => Some((
                genesis.id(),
                durable.as_ref().map_or(genesis.floor(), |d| d.through),
            )),
            _ => None,
        }
    }

    /// The members of the segment a `Segment` or `Lost` basis sealed.
    pub fn sealed_members(&self) -> Option<&[Member]> {
        match self {
            RootBasis::Segment { members, .. } => Some(members),
            RootBasis::Lost { genesis, .. } => Some(&genesis.members),
            _ => None,
        }
    }

    /// The basis of a `Cold → Cold` re-root of `R` (`root`, `prev_through`,
    /// `prev_chain`, `prev_basis`) to `through` with `chain`, folding
    /// `leaves`, as `seal` checks it: `StaleRoot{through: prev_through}`
    /// unless it moves forward, `InvalidBasis` unless it folds exactly
    /// `through − prev_through` leaves, `ChainMismatch{chain}` (the folded
    /// chain) unless `chain` is the fold.
    pub fn fold(
        root: &[u8],
        prev_through: Lsn,
        prev_chain: Digest32,
        prev_basis: RootBasis,
        through: Lsn,
        chain: Digest32,
        leaves: Vec<Digest32>,
    ) -> LogResult<Self> {
        if through <= prev_through {
            return Err(LogError::StaleRoot {
                through: prev_through,
            });
        }
        if u64::try_from(leaves.len()).ok() != Some(through.0 - prev_through.0) {
            return Err(LogError::InvalidBasis);
        }
        let folded = chain_fold_leaves(prev_chain, &leaves);
        if folded != chain {
            return Err(LogError::ChainMismatch { chain: folded });
        }
        Ok(Self::reroot(
            root,
            prev_through,
            prev_chain,
            prev_basis,
            leaves,
        ))
    }

    /// The basis of a re-root of `R` (`root`, `through`, `chain`, `basis`)
    /// that folds `leaves`.
    pub fn reroot(
        root: &[u8],
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        leaves: Vec<Digest32>,
    ) -> Self {
        RootBasis::Reroot {
            prev: Box::new(RootPrev {
                root: root_digest(root),
                through,
                chain,
                basis,
                leaves,
            }),
        }
    }

    /// Canonical bytes: u8 0 `Empty`; 1 `Segment`: segment u128, base u64,
    /// members (as in a genesis), end u64, the fence certificate; 2
    /// `Reroot`: a previous root; 3 `Lost`: the genesis (u32 length,
    /// [`SegmentGenesis::bytes`]), the fence certificate, the evidence (u8
    /// count of keepers u128, statement u32-length-prefixed), the durable
    /// root (u8 0, or 1 and [`DurableRoot::put`]); 4 `Fork`: the parent db (as
    /// in a genesis), the [`ForkFrom`] (u8 0 a previous root; u8 1 a
    /// flush: [`ForkFrom`]'s bytes), cap u64. A previous root is the root digest
    /// 32 bytes, through u64, chain 32 bytes, its basis (recursively),
    /// leaves (u32 count, 32 bytes each).
    pub fn put(&self, out: &mut Vec<u8>) {
        match self {
            RootBasis::Empty => out.push(0),
            RootBasis::Segment {
                segment,
                base,
                members,
                end,
                certificate,
            } => {
                out.push(1);
                out.extend_from_slice(&segment.0.to_be_bytes());
                out.extend_from_slice(&base.0.to_be_bytes());
                put_members(out, members);
                out.extend_from_slice(&end.0.to_be_bytes());
                certificate.put(out);
            }
            RootBasis::Reroot { prev } => {
                out.push(2);
                prev.put(out);
            }
            RootBasis::Lost {
                genesis,
                certificate,
                evidence,
                durable,
            } => {
                out.push(3);
                put_bytes(out, &genesis.bytes());
                certificate.put(out);
                out.push(u8::try_from(evidence.keepers.len()).unwrap_or(u8::MAX));
                for keeper in evidence.keepers.iter().take(usize::from(u8::MAX)) {
                    out.extend_from_slice(&keeper.0.to_be_bytes());
                }
                put_bytes(out, &evidence.statement);
                match durable {
                    None => out.push(0),
                    Some(durable) => {
                        out.push(1);
                        durable.put(out);
                    }
                }
            }
            RootBasis::Fork { parent, from, cap } => {
                out.push(4);
                put_db(out, parent);
                from.put(out);
                out.extend_from_slice(&cap.0.to_be_bytes());
            }
            RootBasis::Flush(flush) => {
                out.push(5);
                flush.put(out);
            }
        }
    }

    pub(crate) fn read(input: &mut Cursor<'_>, depth: usize) -> Option<Self> {
        match input.u8()? {
            0 => Some(RootBasis::Empty),
            1 => Some(RootBasis::Segment {
                segment: SegmentId(input.u128()?),
                base: Lsn(input.u64()?),
                members: input.members()?,
                end: Lsn(input.u64()?),
                certificate: FenceCertificate::read(input)?,
            }),
            2 if depth < MAX_REROOT_DEPTH => Some(RootBasis::Reroot {
                prev: Box::new(RootPrev::read(input, depth)?),
            }),
            3 if depth < MAX_REROOT_DEPTH => Some(RootBasis::Lost {
                genesis: {
                    let len = input.u32()? as usize;
                    let mut inner = Cursor(input.take(len)?);
                    let genesis = SegmentGenesis::read_at(&mut inner, depth + 1)?;
                    if !inner.0.is_empty() {
                        return None;
                    }
                    Box::new(genesis)
                },
                certificate: FenceCertificate::read(input)?,
                evidence: {
                    let count = usize::from(input.u8()?);
                    let keepers = (0..count)
                        .map(|_| Some(KeeperId(input.u128()?)))
                        .collect::<Option<_>>()?;
                    let len = input.u32()? as usize;
                    LossEvidence {
                        keepers,
                        statement: Bytes::copy_from_slice(input.take(len)?),
                    }
                },
                durable: match input.u8()? {
                    0 => None,
                    1 => Some(DurableRoot::read(input)?),
                    _ => return None,
                },
            }),
            4 if depth < MAX_REROOT_DEPTH => Some(RootBasis::Fork {
                parent: input.db()?,
                from: ForkFrom::read(input, depth)?,
                cap: Lsn(input.u64()?),
            }),
            5 if depth < MAX_REROOT_DEPTH => {
                Some(RootBasis::Flush(Box::new(FlushBasis::read(input, depth)?)))
            }
            _ => None,
        }
    }

    /// Decodes exactly [`RootBasis::put`]'s bytes.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes);
        let basis = Self::read(&mut input, 0)?;
        input.0.is_empty().then_some(basis)
    }

    /// Decodes one basis from the front of `bytes` ([`RootBasis::put`]'s
    /// bytes) and returns it with the rest.
    pub fn decode_prefix(bytes: &[u8]) -> Option<(Self, &[u8])> {
        let mut input = Cursor(bytes);
        let basis = Self::read(&mut input, 0)?;
        Some((basis, input.0))
    }
}

/// The newest durable flush root of a segment declared lost
/// ([`RootBasis::Lost`], [`Next::End`]): the root's [`root_digest`], its
/// `through` and chain there, and the segment writer's [`BatchSeal`] of the
/// batch that ends exactly at `through`, signed under the durable context
/// ([`BatchSeal::durable_message`]). The seal proves the chain and that
/// `through` was committed (`commit ≥ through`) without any keeper; the
/// root object itself is RTDB's. `last_masking` is the root's own (RTDB's
/// `RootRef.last_masking`): the declared `End` records it, as a park
/// records the parker's.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DurableRoot {
    /// [`root_digest`] of the root's reference bytes.
    pub root: [u8; 32],
    pub through: Lsn,
    pub chain: Digest32,
    /// The writer's seal with `last = through`, `chain = chain` and
    /// `commit ≥ through`.
    pub seal: BatchSeal,
    /// The history's `last_masking` at `through`.
    pub last_masking: Lsn,
}

impl DurableRoot {
    /// Whether this root is a committed batch end of the segment
    /// `genesis`: `base ≤ through` (a root at `base − 1` is no durable
    /// root of this segment: the loss without one records exactly that),
    /// `seal.last = through`, `seal.chain = chain`, `seal.commit ≥
    /// through`, the seal verifies under `genesis.segment_key` over
    /// [`BatchSeal::durable_message`], and
    /// `masking_base ≤ last_masking ≤ through`.
    /// `InvalidBasis` otherwise.
    pub fn check(&self, genesis: &SegmentGenesis) -> LogResult<()> {
        self.check_under(
            genesis.id(),
            genesis.base,
            &genesis.segment_key,
            Some(genesis.masking_base),
        )
    }

    /// [`DurableRoot::check`] for the segment `id` with base `base` and key
    /// `segment_key`, without its genesis: `masking_base`, when known, bounds
    /// `last_masking` from below.
    pub fn check_under(
        &self,
        id: SegmentId,
        base: Lsn,
        segment_key: &[u8; 32],
        masking_base: Option<Lsn>,
    ) -> LogResult<()> {
        let seal = &self.seal;
        let holds = base <= self.through
            && masking_base.is_none_or(|m| m <= self.last_masking)
            && self.last_masking <= self.through
            && seal.last == self.through
            && seal.chain == self.chain
            && seal.commit >= self.through
            && keys::verify_signature(
                segment_key,
                &BatchSeal::durable_message(id, seal.last, &seal.chain, seal.commit),
                &seal.signature.0,
            );
        if holds {
            Ok(())
        } else {
            Err(LogError::InvalidBasis)
        }
    }

    /// Whether `root` (a root reference's bytes) is this one.
    pub fn names(&self, root: &[u8]) -> bool {
        root_digest(root) == self.root
    }

    /// Canonical bytes: root digest 32, through u64, chain 32, the seal
    /// ([`BatchSeal::put`]), last_masking u64.
    pub fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.root);
        out.extend_from_slice(&self.through.0.to_be_bytes());
        out.extend_from_slice(&self.chain);
        self.seal.put(out);
        out.extend_from_slice(&self.last_masking.0.to_be_bytes());
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        Some(Self {
            root: input.array()?,
            through: Lsn(input.u64()?),
            chain: input.array()?,
            seal: BatchSeal::read(input)?,
            last_masking: Lsn(input.u64()?),
        })
    }
}

/// SHA-256 of a root reference's bytes (`Predecessor::Root.digest`).
pub fn root_digest(root: &[u8]) -> [u8; 32] {
    Sha256::digest(root).into()
}

/// A parent database's immutable root, as a [`RootFetch`] fetched it: the
/// root object's bytes (which [`root_digest`] must map to the digest a fork
/// names) and, decoded from them by the caller (roots are RTDB's format),
/// the database the root object belongs to, the root's `through`, its
/// chain there and its own basis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedRoot {
    pub bytes: Bytes,
    pub db: DbRef,
    pub through: Lsn,
    pub chain: Digest32,
    pub basis: RootBasis,
}

/// Fetches a parent database's immutable root by digest. A fork child's
/// basis (`RootBasis::Fork`) is checked against it when the child's head is
/// created (`adopt`) and when it first leaves `Cold` (`seal`), and history
/// proofs of inherited records fetch through it. Roots are immutable, so
/// the parent's current head is never needed. Synchronous: a caller backs
/// it with a cache or a blocking read.
pub trait RootFetch: Send + Sync {
    /// The root of `parent` whose reference digests to `digest`, or `None`
    /// when it cannot be fetched.
    fn fetch_root(&self, parent: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot>;
}

/// Fetches nothing: every check that needs a parent root fails closed.
pub struct NoRoots;

impl RootFetch for NoRoots {
    fn fetch_root(&self, _parent: &DbRef, _digest: &[u8; 32]) -> Option<FetchedRoot> {
        None
    }
}

/// Fail early on a fork: when `basis` is `Fork{parent, from, ..}`, the
/// parent root `from` names is fetched through `roots` and must be the one
/// stated: for `ForkFrom::Root(prev)`, the fetched root's database is
/// `parent` and its digest, `through`, chain and basis are `prev`'s; for
/// `ForkFrom::Flush{durable, ..}`, its database is `parent` and its digest,
/// `through` and chain are `durable`'s. `RootUnavailable` when there is no
/// hook or the root cannot be fetched, `ForkParent` on a mismatch. Other
/// bases pass; a basis never changes once its head exists.
pub fn check_fork_parent(basis: &RootBasis, roots: Option<&dyn RootFetch>) -> LogResult<()> {
    let RootBasis::Fork { parent, from, .. } = basis else {
        return Ok(());
    };
    let digest = match from {
        ForkFrom::Root(prev) => prev.root,
        ForkFrom::Flush { durable, .. } => durable.root,
    };
    let fetched = roots
        .and_then(|roots| roots.fetch_root(parent, &digest))
        .ok_or(LogError::RootUnavailable)?;
    let (through, chain) = from.at();
    let same = fetched.db == *parent
        && root_digest(&fetched.bytes) == digest
        && fetched.through == through
        && fetched.chain == chain
        && match from {
            ForkFrom::Root(prev) => fetched.basis == prev.basis,
            ForkFrom::Flush { .. } => true,
        };
    if same {
        Ok(())
    } else {
        Err(LogError::ForkParent)
    }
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
    /// `basis` is what the root is exact over ([`RootBasis`]): the segment
    /// a park from `Hot` sealed with its fence certificate (`through` is
    /// its `E`, `chain` its chain), the previous root and the folded leaves
    /// of a cold re-root, or `Empty` after `create` or a fork's `adopt`.
    Cold {
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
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
    /// segment's, the parked root's, or on a declared loss the durable
    /// root's chain, else the segment's base chain). History proofs anchor on it only when `root` is
    /// present.
    ///
    /// `basis` is the segment the seal fenced, with its certificate (a
    /// minority one for a declared loss), or the parked root's basis.
    End {
        end: Lsn,
        root: Option<Bytes>,
        chain: Digest32,
        basis: RootBasis,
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

    /// Whether a head value read back may be acted on: a `Cold` or `End`
    /// root's basis admits its `through` (or `end`) and `chain`
    /// ([`RootBasis::check`]), and an `End` is `lost` exactly when its
    /// basis is a declared loss's (`UnprovenLoss` otherwise). A declared
    /// loss with a durable root names that root: the head's root bytes
    /// digest to `durable.root` (`InvalidBasis` otherwise, or when the head
    /// has no root). `Hot` heads pass (their genesis is checked by keepers
    /// and walkers).
    pub fn check_basis(&self, verifier: &dyn IdentityVerifier) -> LogResult<()> {
        let (through, chain, basis, root) = match self {
            Head::Hot { .. } => return Ok(()),
            Head::Cold {
                through,
                chain,
                basis,
                root,
                ..
            } => (*through, chain, basis, Some(root)),
            Head::End {
                end,
                chain,
                basis,
                lost,
                root,
                ..
            } => {
                if *lost != basis.is_lost() {
                    return Err(LogError::UnprovenLoss);
                }
                (*end, chain, basis, root.as_ref())
            }
        };
        if let RootBasis::Lost {
            durable: Some(durable),
            ..
        } = basis
            && !root.is_some_and(|root| durable.names(root))
        {
            return Err(LogError::InvalidBasis);
        }
        basis.check(through, chain, verifier)
    }

    /// The position the history has reached as far as this value records:
    /// `through` when cold, `end` when ended (a declared loss's durable
    /// root's `through`, or its segment's `base − 1` without one), the
    /// segment's `base − 1` when hot.
    pub fn recorded(&self) -> Lsn {
        match self {
            Head::Hot { genesis, .. } => genesis.floor(),
            Head::Cold { through, .. } => *through,
            Head::End { end, .. } => *end,
        }
    }
}

/// A head register version, by contract: `create` writes 1, `adopt` writes
/// `after + 1` (the old pool's `End` version for a pool move, 0 for a
/// fork), and every successful `seal` writes exactly `expected + 1`. So it
/// rises by one per CAS and never goes back for a database id, even
/// across a pool move: a caller may derive the writer's tenure epoch from
/// it.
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

const HEAD_TAG: &[u8] = b"logkeeper/head/v12\0";

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(bytes);
}

impl HeadRecord {
    /// Tag, format u16, db, version u64, nonce u128, then the value: u8 1
    /// Hot (genesis u32-length-prefixed, writer 32 bytes), 2 Cold (root
    /// u32-length-prefixed, through u64, chain 32 bytes, basis, last
    /// masking u64), 3 End (end u64, root u8 0 | 1 u32-length-prefixed,
    /// chain 32 bytes, basis, successor u8 0 | 1 pool and db u128, lost u8,
    /// last masking u64). `basis` is [`RootBasis::put`].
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
                basis,
                last_masking,
            } => {
                out.push(2);
                put_bytes(&mut out, root);
                out.extend_from_slice(&through.0.to_be_bytes());
                out.extend_from_slice(chain);
                basis.put(&mut out);
                out.extend_from_slice(&last_masking.0.to_be_bytes());
            }
            Head::End {
                end,
                root,
                chain,
                basis,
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
                basis.put(&mut out);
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
                    basis: RootBasis::read(&mut input, 0)?,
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
                basis: RootBasis::read(&mut input, 0)?,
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
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Next {
    /// A new segment with `base = E + 1`. `writer` must be the sealer's own
    /// key: the writer of a successor is the process that saw the CAS
    /// succeed (the writer rule). A planned move has the old writer fence
    /// its segment, after which the new writer seals at once (a fence of a
    /// fenced segment is admitted for anyone in scope).
    ///
    /// `checkpoint` (from `Hot` only; `InvalidBasis` from `Cold`) is the
    /// newest flush root of the sealed segment, as RTDB knows it
    /// (Logkeeper cannot list RTDB's roots): it must check under the old
    /// genesis ([`DurableRoot::check`]) and lie at or below the recovered
    /// `E` (`InvalidBasis`). The new genesis's link carries it
    /// ([`Checkpoint`]), so continuity walks stop there.
    Hot {
        writer: KeyDigest,
        checkpoint: Option<DurableRoot>,
    },
    /// Park, or re-root a cold database (S6, split):
    /// - from `Hot`: `through` must equal the recovered end `E` exactly
    ///   (otherwise `TailBeyondRoot{end}` or `RootBeyondTail{end}`);
    /// - from `Cold{R}`: `through > R.through` (otherwise
    ///   `StaleRoot{through: R.through}`). A catalog-only root folds `n ≥ 1`
    ///   records that no segment holds (`n = 1` for a cold `Restored`):
    ///   `leaves` are their leaf digests ([`leaf_digest`]), in order, so
    ///   `through = R.through + n` and `chain = chain_fold_leaves(R.chain,
    ///   leaves)` (`InvalidBasis` otherwise). The new head's basis is
    ///   `Reroot{prev: {R's root digest, R.through, R.chain, R's basis,
    ///   leaves}}`, so a buggy restore can only add records, never rewrite.
    ///
    /// `last_masking` is the history's at `through`; the register keeps the
    /// larger of it and what recovery found (Q17).
    ///
    /// `chain` is the history's chain digest at `through`. From `Hot` it
    /// must equal the recovered chain at `E` (`ChainMismatch{chain}`
    /// otherwise, carrying the recovered one) and `leaves` must be empty
    /// (`InvalidBasis`); the new head's basis is the fenced segment with
    /// its certificate.
    Cold {
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        leaves: Vec<Digest32>,
        last_masking: Lsn,
    },
    /// Terminal, with `end = E`. `root`, when given, must be the image
    /// exact at `E` (a pool move flushes first, as a park does); from
    /// `Cold{R}` an absent root records `R`.
    ///
    /// `lost: true` is a declared loss and needs `evidence`; `lost: false`
    /// takes none. The seal still tries the quorum fence first; only when
    /// that reaches a minority, and the evidence names at least
    /// `MEMBERS − QUORUM + 1` distinct members of the segment, does it CAS
    /// without one (the one exception to S2), recording `end = base − 1`,
    /// or, with `durable`, the declarer's newest durable flush root of the
    /// segment: `end = durable.through` and its chain, which
    /// [`DurableRoot::check`] under the segment's genesis, and `root`
    /// must be that root's reference bytes (`InvalidBasis` otherwise).
    /// Acknowledged writes above the newest durable root are lost. Every
    /// other seal from Hot fences a quorum or refuses. `durable` comes only
    /// with `lost` (`InvalidBasis`).
    ///
    /// The `End`'s `last_masking` is `durable.last_masking` (the root's
    /// own), or the segment's `masking_base` without a durable root.
    End {
        root: Option<Bytes>,
        successor: Option<(PoolId, DbId)>,
        lost: bool,
        evidence: Option<LossEvidence>,
        durable: Option<DurableRoot>,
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
    /// `End{lost: true}` whose fence reached a quorum: nothing is lost, so
    /// the declaration is refused and nothing is written (wire code
    /// `not-lost`, "quorum reachable"). The segment is fenced; the caller
    /// runs a normal seal or failover of the same database instead.
    NotLost,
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
    /// A root's [`RootBasis`] does not hold: a re-root whose `through` or
    /// `chain` is not its previous root's with the folded leaves on, a
    /// re-root that folds nothing, leaves given on a park from `Hot`, or an
    /// empty basis claiming `through = 0` with another chain.
    InvalidBasis,
    /// A fork's basis names a parent root that is not the one fetched
    /// ([`check_fork_parent`]).
    ForkParent,
    /// A fork's parent root could not be fetched, or no [`RootFetch`] is
    /// set: `adopt` of a fork child and `seal` from a fork child's `Cold`
    /// head fail closed.
    RootUnavailable,
    /// A [`ForkFrom::Flush`] continuity walk from the flushing segment to
    /// its prior root needs `links` segment links, past `max`
    /// ([`MAX_FORK_WALK`]); wire code `chain-too-long`. Fork from a root
    /// nearer the parent (park it, or flush after a seal) instead.
    ChainTooLong {
        links: u32,
        max: u32,
    },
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
        match self {
            LogError::NotLost => formatter.write_str("not-lost: quorum reachable"),
            LogError::ChainTooLong { links, max } => {
                write!(formatter, "chain-too-long: {links} links, at most {max}")
            }
            other => fmt::Debug::fmt(other, formatter),
        }
    }
}

impl std::error::Error for LogError {}

pub type LogResult<T> = std::result::Result<T, LogError>;

impl LogError {
    /// `ChainTooLong` for a walk of `links` links past [`MAX_FORK_WALK`].
    pub fn chain_too_long(links: usize) -> Self {
        LogError::ChainTooLong {
            links: u32::try_from(links).unwrap_or(u32::MAX),
            max: MAX_FORK_WALK as u32,
        }
    }
}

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
    /// Sets the hook that fetches a parent database's root by digest:
    /// `adopt` with a `RootBasis::Fork` and `seal` from a `Cold` head whose
    /// basis is a `Fork` check the parent root through it, and refuse with
    /// `RootUnavailable` while it is unset.
    fn set_root_fetch(&self, roots: std::sync::Arc<dyn RootFetch>);

    /// The head, by a strongly consistent read. `None` if never created.
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Option<Versioned<Head>>>>;

    /// Creates the head as `Cold{root, through: 0, chain: EMPTY_CHAIN,
    /// basis: Empty, last_masking: 0}`,
    /// create-only (`If-None-Match: *`). `Exists` if any head exists.
    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>>;

    /// Creates the head as `Cold{root, through, chain, basis,
    /// last_masking}` at version `after + 1`, create-only (`chain` is the
    /// history's chain digest at `through`, as the old `End.chain` or the
    /// fork's parent cut records it; a fork's `through` is its `cap`;
    /// `basis` is the old `End.basis` for a
    /// pool move, a `RootBasis::Fork` for a fork, checked by
    /// [`RootBasis::check`]: `InvalidFence` or `InvalidBasis` otherwise;
    /// `after` is the old `End`'s version for a pool move, so the same
    /// database id never reuses a version, and `HeadVersion(0)` for a fork,
    /// a new id):
    /// a pool move's successor rebuilt from the old pool's `End{root, end}`
    /// (`through = end`), or a fork (`root` is a `ForkRoot` covering its
    /// cut). `Exists` if a head is there, which a repair forward treats as
    /// done.
    #[allow(clippy::too_many_arguments)]
    fn adopt<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
        after: HeadVersion,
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
    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<FenceCertificate>>;

    /// Writer only: keepers may forget records at or below `through` (a
    /// root's `through`). `last_masking` survives.
    fn trim<'a>(&'a self, segment: &'a SegmentRef, through: Lsn) -> BoxFuture<'a, LogResult<()>>;

    /// Attests the floor of the segment a parked head sealed, for a writer
    /// that died between its parking CAS and its own trim: if the head is
    /// `Cold` (or `End` with a root, not lost) and its `sealed` fence
    /// certificate admits the recorded end exactly, an in-scope node signs
    /// a floor at exactly that end with its identity and sends it, with
    /// the certificate, to the segment's members, which then may forget
    /// records at or below it (Logkeeper's cell-wide epoch forget needs
    /// the fact, SPEC r4 §2.9). Idempotent; any in-scope node may call it.
    /// The default does nothing: an implementation without keeper-held
    /// epochs has nothing to attest.
    fn seal_floor<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<()>> {
        let _ = db;
        Box::pin(async { Ok(()) })
    }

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

    /// Writer only: its seal of the committed batch ending exactly at
    /// `through` (`commit ≥ through`), under the durable context
    /// ([`BatchSeal::durable_message`]), for a flush root there to keep as
    /// [`DurableRoot::seal`]. `NotWriter` unless this handle writes
    /// `segment`, `NotFound` if `through` is no batch end it holds,
    /// `Unavailable` while uncommitted. The default refuses (`NotWriter`):
    /// an implementation that never declares a loss with a durable root
    /// (the reference, whose fence always reaches a quorum) signs nothing.
    fn durable_seal(&self, segment: &SegmentRef, through: Lsn) -> LogResult<BatchSeal> {
        let _ = (segment, through);
        Err(LogError::NotWriter)
    }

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
                        current = log
                            .predecessor(&current)
                            .await?
                            .ok_or(LogError::Corrupted)?;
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
        }
    }

    /// Keepers 1 to 6's identities, trusted by one verifier.
    fn ids() -> &'static identity::TestIdentities {
        static IDS: std::sync::OnceLock<identity::TestIdentities> = std::sync::OnceLock::new();
        IDS.get_or_init(|| {
            let ids = identity::TestIdentities::new();
            for k in 1..=6 {
                ids.issue(KeeperId(k));
            }
            ids
        })
    }

    fn certificate(segment: SegmentId, replies: &[(u128, u64, Digest32)]) -> FenceCertificate {
        FenceCertificate {
            replies: replies
                .iter()
                .map(|&(k, accepted, chain)| {
                    SignedFenced::sign(&ids().issue(KeeperId(k)), segment, Lsn(accepted), chain, 1_000)
                        .unwrap()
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
                base: Lsn(5),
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
                checkpoint: None,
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

    /// A segment id commits to every genesis field: changing any one of
    /// them (the key, which the id hashes directly, included) changes it.
    #[test]
    fn changing_any_genesis_field_changes_the_id() {
        let g = genesis();
        let id = g.id();
        type Change = fn(&mut SegmentGenesis);
        let changes: [(&str, Change); 14] = [
            ("format", |g| g.format += 1),
            ("db.cell", |g| g.db.cell = CellId::new("d").unwrap()),
            ("db.pool", |g| g.db.pool = PoolId::new("q").unwrap()),
            ("db.db", |g| g.db.db = DbId(8)),
            ("writer", |g| g.writer[0] ^= 1),
            ("writer_node", |g| g.writer_node = NodeId(3)),
            ("segment_key", |g| g.segment_key[0] ^= 1),
            ("base", |g| g.base = Lsn(12)),
            ("predecessor", |g| {
                if let Predecessor::Segment { end, .. } = &mut g.predecessor {
                    end.0 += 1;
                }
            }),
            ("predecessor checkpoint", |g| {
                if let Predecessor::Segment { checkpoint, .. } = &mut g.predecessor {
                    *checkpoint = Some(Box::new(Checkpoint {
                        root: DurableRoot {
                            root: [1; 32],
                            through: Lsn(10),
                            chain: [6; 32],
                            seal: BatchSeal {
                                last: Lsn(10),
                                chain: [6; 32],
                                commit: Lsn(10),
                                signature: Signature([7; 64]),
                            },
                            last_masking: Lsn(0),
                        },
                        segment_key: [5; 32],
                        genesis_digest: [0; 32],
                    }));
                }
            }),
            ("members", |g| g.members[0].keeper = KeeperId(9)),
            ("member zone", |g| g.members[0].zone = "z".to_owned()),
            ("masking_base", |g| g.masking_base = Lsn(4)),
            ("nonce", |g| g.nonce += 1),
        ];
        for (field, change) in changes {
            let mut other = g.clone();
            change(&mut other);
            assert_ne!(other, g, "{field}: the change applies");
            assert_ne!(other.id(), id, "{field}");
        }
        // The key and the genesis digest recompute the id.
        assert_eq!(segment_id(&g.segment_key, &g.digest()), id);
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
                root: Bytes::from_static(b"flush"),
                through: Lsn(12),
                chain: [3; 32],
                basis: RootBasis::Flush(Box::new(FlushBasis {
                    segment: Box::new(g.clone()),
                    seal: BatchSeal {
                        last: Lsn(12),
                        chain: [3; 32],
                        commit: Lsn(12),
                        signature: Signature([1; 64]),
                    },
                    walk: vec![g.clone()],
                    prior: None,
                })),
                last_masking: Lsn(4),
            },
            Head::Cold {
                root: Bytes::from_static(b"root"),
                through: Lsn(9),
                chain: [3; 32],
                basis: RootBasis::reroot(
                    b"r0",
                    Lsn(7),
                    [2; 32],
                    RootBasis::Fork {
                        parent: g.db.clone(),
                        from: ForkFrom::Flush {
                            durable: DurableRoot {
                                root: [1; 32],
                                through: Lsn(6),
                                chain: [1; 32],
                                seal: BatchSeal {
                                    last: Lsn(6),
                                    chain: [1; 32],
                                    commit: Lsn(6),
                                    signature: Signature([2; 64]),
                                },
                                last_masking: Lsn(0),
                            },
                            segment: Box::new(g.clone()),
                            walk: vec![g.clone()],
                            prior: Some(Box::new(RootPrev {
                                root: [1; 32],
                                through: Lsn(6),
                                chain: [1; 32],
                                basis: RootBasis::Empty,
                                leaves: Vec::new(),
                            })),
                        },
                        cap: Lsn(5),
                    },
                    vec![[8; 32], [9; 32]],
                ),
                last_masking: Lsn(4),
            },
            Head::End {
                end: Lsn(9),
                root: Some(Bytes::from_static(b"r")),
                chain: [4; 32],
                basis: RootBasis::lost(
                    &SegmentRef::new(g.clone()),
                    certificate(g.id(), &[(4, 9, [4; 32])]),
                    LossEvidence {
                        keepers: vec![KeeperId(5), KeeperId(6)],
                        statement: Bytes::from_static(b"ticket"),
                    },
                    Some(DurableRoot {
                        root: root_digest(b"r"),
                        through: Lsn(9),
                        chain: [4; 32],
                        seal: BatchSeal {
                            last: Lsn(9),
                            chain: [4; 32],
                            commit: Lsn(9),
                            signature: Signature([3; 64]),
                        },
                        last_masking: Lsn(7),
                    }),
                ),
                successor: Some((PoolId::new("q").unwrap(), DbId(3))),
                lost: true,
                last_masking: Lsn(7),
            },
            Head::End {
                end: Lsn(0),
                root: None,
                chain: EMPTY_CHAIN,
                basis: RootBasis::Empty,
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

    /// Fence replies are signed with the keeper's CA-bound identity: a
    /// key the CA did not issue, or one claiming another member's name, is
    /// refused; a reply signed before the keeper's certificate was renewed
    /// under a new key still verifies.
    #[test]
    fn fence_replies_are_signed_by_ca_bound_identities() {
        let segment = SegmentRef::new(genesis());
        let id = segment.id;
        let at = [9; 32];
        let issued = identity::TestIdentities::new();
        let four = issued.issue(KeeperId(4));
        let five = issued.issue(KeeperId(5));
        let reply = |signer: &dyn IdentitySigner| SignedFenced::sign(signer, id, Lsn(12), at, 1_000).unwrap();
        let old = FenceCertificate {
            replies: vec![reply(&four), reply(&five)],
        };
        assert_eq!(old.check(&segment, &issued), Ok((Lsn(12), at, true)));
        // Keeper 4 renews its certificate under a new key.
        let renewed = issued.renew(KeeperId(4), 7);
        assert_eq!(old.check(&segment, &issued), Ok((Lsn(12), at, true)));
        let new = FenceCertificate {
            replies: vec![reply(&renewed), reply(&five)],
        };
        assert_eq!(new.check(&segment, &issued), Ok((Lsn(12), at, true)));
        assert_ne!(old.replies[0].signature, new.replies[0].signature);
        // A key the CA never issued, and an issued key claiming keeper 5.
        let forger = identity::TestIdentities::untrusted(KeeperId(5), 9);
        let claimed = issued.issue(KeeperId(6)).claiming(KeeperId(5));
        for bad in [reply(&forger), reply(&claimed)] {
            let certificate = FenceCertificate {
                replies: vec![reply(&four), bad],
            };
            assert_eq!(certificate.check(&segment, &issued), Err(LogError::InvalidFence));
        }
        // The signing time is signed: moving it breaks the signature.
        let mut moved = old.clone();
        moved.replies[0].at_ms += 1;
        assert_eq!(moved.check(&segment, &issued), Err(LogError::InvalidFence));
        // Round trip with the certificate chains.
        let mut bytes = Vec::new();
        old.put(&mut bytes);
        assert_eq!(FenceCertificate::decode_prefix(&bytes), Some((old, &[][..])));
    }

    #[test]
    fn a_fence_certificate_binds_e_to_its_max_accepted() {
        let segment = SegmentRef::new(genesis());
        let id = segment.id;
        let base = chain_base(id);
        let at = [9; 32];
        let quorum = certificate(id, &[(4, 12, at), (5, 11, [1; 32])]);
        assert_eq!(quorum.check(&segment, ids()), Ok((Lsn(12), at, true)));
        assert_eq!(quorum.admits(&segment, Lsn(12), &at, false, ids()), Ok(()));
        // A seal whose E is below the certificate's max is refused.
        assert_eq!(
            quorum.admits(&segment, Lsn(11), &at, false, ids()),
            Err(LogError::InvalidFence)
        );
        assert_eq!(
            quorum.admits(&segment, Lsn(12), &[1; 32], false, ids()),
            Err(LogError::InvalidFence)
        );
        // A forged signature, a non-member, a repeated keeper.
        let mut forged = quorum.clone();
        forged.replies[1].signature.signature[3] ^= 1;
        assert_eq!(forged.check(&segment, ids()), Err(LogError::InvalidFence));
        let mut tampered = quorum.clone();
        tampered.replies[0].accepted = Lsn(13);
        assert_eq!(tampered.check(&segment, ids()), Err(LogError::InvalidFence));
        let outsider = certificate(id, &[(4, 12, at), (1, 12, at)]);
        assert_eq!(outsider.check(&segment, ids()), Err(LogError::InvalidFence));
        let twice = certificate(id, &[(4, 12, at), (4, 12, at)]);
        assert_eq!(twice.check(&segment, ids()), Err(LogError::InvalidFence));
        // Another segment's replies.
        let elsewhere = certificate(SegmentId(1), &[(4, 12, at), (5, 12, at)]);
        assert_eq!(elsewhere.check(&segment, ids()), Err(LogError::InvalidFence));
        // Two replies at the max must agree on the chain.
        let split = certificate(id, &[(4, 12, at), (5, 12, [2; 32])]);
        assert_eq!(split.check(&segment, ids()), Err(LogError::InvalidFence));
        // Fewer than a quorum: refused, except for a declared loss.
        let minority = certificate(id, &[(6, 12, at)]);
        assert_eq!(
            minority.admits(&segment, Lsn(12), &at, false, ids()),
            Err(LogError::InvalidFence)
        );
        assert_eq!(minority.admits(&segment, Lsn(10), &base, true, ids()), Ok(()));
        assert_eq!(
            FenceCertificate::default().admits(&segment, Lsn(10), &base, true, ids()),
            Ok(())
        );
        assert_eq!(
            quorum.admits(&segment, Lsn(10), &base, true, ids()),
            Err(LogError::InvalidFence),
            "a quorum answered: no loss"
        );
    }

    #[test]
    fn a_root_basis_checks_through_and_chain_back_to_a_certificate() {
        let segment = SegmentRef::new(genesis());
        let at = [9; 32];
        let parked = RootBasis::sealed(
            &segment,
            Lsn(12),
            certificate(segment.id, &[(4, 12, at), (5, 11, [1; 32])]),
        );
        assert!(parked.names(&segment.genesis));
        assert_eq!(parked.check(Lsn(12), &at, ids()), Ok(()));
        // An orphan root over the same certificate: another through or chain.
        assert_eq!(parked.check(Lsn(11), &at, ids()), Err(LogError::InvalidFence));
        assert_eq!(parked.check(Lsn(12), &[2; 32], ids()), Err(LogError::InvalidFence));
        // A re-root folds leaves onto the parked root.
        let leaves = vec![[3; 32], [4; 32]];
        let folded = chain_fold_leaves(at, &leaves);
        let reroot = RootBasis::reroot(b"r", Lsn(12), at, parked.clone(), leaves.clone());
        assert_eq!(reroot.check(Lsn(14), &folded, ids()), Ok(()));
        assert_eq!(reroot.check(Lsn(15), &folded, ids()), Err(LogError::InvalidBasis));
        assert_eq!(
            reroot.check(Lsn(14), &at, ids()),
            Err(LogError::InvalidBasis),
            "a rewrite"
        );
        // Twice over, and back to the certificate.
        let more = chain_fold_leaves(folded, &[[5; 32]]);
        let again = RootBasis::reroot(b"r2", Lsn(14), folded, reroot.clone(), vec![[5; 32]]);
        assert_eq!(again.check(Lsn(15), &more, ids()), Ok(()));
        assert_eq!(
            RootBasis::decode(&{
                let mut out = Vec::new();
                again.put(&mut out);
                out
            }),
            Some(again.clone())
        );
        // A previous root that its own basis does not admit.
        let forged = RootBasis::reroot(b"r", Lsn(12), [2; 32], parked.clone(), leaves.clone());
        let forged_chain = chain_fold_leaves([2; 32], &leaves);
        assert_eq!(
            forged.check(Lsn(14), &forged_chain, ids()),
            Err(LogError::InvalidFence)
        );
        // A re-root that folds nothing; a fork never folds (its cap cuts
        // the parent's newest root).
        let empty = RootBasis::reroot(b"r", Lsn(12), at, parked.clone(), Vec::new());
        assert_eq!(empty.check(Lsn(12), &at, ids()), Err(LogError::InvalidBasis));
        let fork = |cap: u64, leaves: Vec<Digest32>| RootBasis::Fork {
            parent: segment.genesis.db.clone(),
            from: ForkFrom::Root(Box::new(RootPrev {
                root: [0; 32],
                through: Lsn(12),
                chain: at,
                basis: parked.clone(),
                leaves,
            })),
            cap: Lsn(cap),
        };
        assert_eq!(fork(12, vec![]).check(Lsn(12), &at, ids()), Ok(()));
        assert_eq!(
            fork(12, vec![]).check(Lsn(12), &[7; 32], ids()),
            Err(LogError::InvalidBasis),
            "at the parent root's through, its chain"
        );
        assert_eq!(
            fork(13, vec![]).check(Lsn(13), &at, ids()),
            Err(LogError::InvalidBasis),
            "cap > prev.through"
        );
        assert_eq!(
            fork(12, vec![]).check(Lsn(11), &at, ids()),
            Err(LogError::InvalidBasis),
            "the child's through is the cap"
        );
        // A cap below the parent root: the child's through is the cap.
        assert_eq!(fork(11, vec![]).check(Lsn(11), &[7; 32], ids()), Ok(()));
        assert_eq!(fork(11, vec![]).check(Lsn(12), &at, ids()), Err(LogError::InvalidBasis));
        assert_eq!(
            fork(12, vec![[1; 32]]).check(Lsn(12), &at, ids()),
            Err(LogError::InvalidBasis),
            "a fork carries no leaves"
        );
        // `Empty` is create's root only: a stripped basis fails.
        assert_eq!(RootBasis::Empty.check(Lsn(0), &EMPTY_CHAIN, ids()), Ok(()));
        assert_eq!(
            RootBasis::Empty.check(Lsn(0), &at, ids()),
            Err(LogError::InvalidBasis)
        );
        assert_eq!(
            RootBasis::Empty.check(Lsn(12), &at, ids()),
            Err(LogError::InvalidBasis)
        );
    }

    /// A minority certificate is admissible only as a declared loss with
    /// evidence: never for a park or a non-lost end, even of an empty
    /// segment.
    #[test]
    fn a_minority_certificate_admits_only_a_declared_loss_with_evidence() {
        let segment = SegmentRef::new(genesis());
        let (floor, base) = (segment.genesis.floor(), chain_base(segment.id));
        let minority = certificate(segment.id, &[(4, 10, base)]);
        let parked = RootBasis::sealed(&segment, floor, minority.clone());
        assert_eq!(parked.check(floor, &base, ids()), Err(LogError::InvalidFence));
        let evidence = LossEvidence {
            keepers: vec![KeeperId(5), KeeperId(6)],
            statement: Bytes::from_static(b"ticket"),
        };
        let lost = RootBasis::lost(&segment, minority.clone(), evidence.clone(), None);
        assert_eq!(lost.check(floor, &base, ids()), Ok(()));
        assert_eq!(lost.check(Lsn(12), &[9; 32], ids()), Err(LogError::InvalidFence));
        let thin = LossEvidence {
            keepers: vec![KeeperId(5)],
            statement: Bytes::new(),
        };
        assert_eq!(
            RootBasis::lost(&segment, minority.clone(), thin, None).check(floor, &base, ids()),
            Err(LogError::UnprovenLoss)
        );
        let quorum = certificate(segment.id, &[(4, 10, base), (5, 10, base)]);
        assert_eq!(
            RootBasis::lost(&segment, quorum, evidence.clone(), None).check(floor, &base, ids()),
            Err(LogError::InvalidFence),
            "a quorum answered: no loss"
        );
        // The head ties `lost` to the basis.
        let end = |lost, basis| Head::End {
            end: floor,
            root: None,
            chain: base,
            basis,
            successor: None,
            lost,
            last_masking: Lsn(0),
        };
        assert_eq!(end(true, lost.clone()).check_basis(ids()), Ok(()));
        assert_eq!(
            end(false, lost.clone()).check_basis(ids()),
            Err(LogError::UnprovenLoss)
        );
        assert_eq!(
            end(true, parked.clone()).check_basis(ids()),
            Err(LogError::UnprovenLoss)
        );
        assert_eq!(
            end(false, parked).check_basis(ids()),
            Err(LogError::InvalidFence)
        );
    }

    /// A declared loss keeps its newest durable root: the basis records the
    /// root's `through` and chain, proved by the writer's seal alone. A
    /// forged entry is refused; without one, `through = base − 1`.
    #[test]
    fn a_declared_loss_keeps_a_durable_root_the_writer_sealed() {
        let writer = Signer::from_seed(&[42; 32]);
        let mut g = genesis();
        g.segment_key = writer.public_key();
        let segment = SegmentRef::new(g);
        let (floor, base) = (segment.genesis.floor(), chain_base(segment.id));
        // Records at 11..=13; the flush root is at 13.
        let r = Lsn(13);
        let chain = chain_fold_leaves(base, &[[1; 32], [2; 32], [3; 32]]);
        let sign = |signer: &Signer, last: Lsn, chain: Digest32, commit: Lsn| BatchSeal {
            last,
            chain,
            commit,
            signature: Signature(signer.sign(&BatchSeal::durable_message(segment.id, last, &chain, commit))),
        };
        let durable = DurableRoot {
            root: root_digest(b"root@13"),
            through: r,
            chain,
            seal: sign(&writer, r, chain, r),
            last_masking: Lsn(12),
        };
        let evidence = LossEvidence {
            keepers: vec![KeeperId(5), KeeperId(6)],
            statement: Bytes::from_static(b"ticket"),
        };
        // The survivor holds 14: above `through`, no chain there to compare.
        let minority = certificate(segment.id, &[(4, 14, [9; 32])]);
        let basis = |durable| RootBasis::lost(&segment, minority.clone(), evidence.clone(), durable);
        let kept = basis(Some(durable));
        assert_eq!(kept.check(r, &chain, ids()), Ok(()));
        assert_eq!(kept.sealed_at(), Some((segment.id, r)));
        assert_eq!(
            kept.check(floor, &base, ids()),
            Err(LogError::InvalidBasis),
            "the root is at the durable through"
        );
        assert_eq!(RootBasis::decode(&{
            let mut out = Vec::new();
            kept.put(&mut out);
            out
        }), Some(kept.clone()));
        let end = |root: Option<&'static [u8]>, basis: RootBasis, end, chain| Head::End {
            end,
            root: root.map(Bytes::from_static),
            chain,
            basis,
            successor: None,
            lost: true,
            last_masking: Lsn(12),
        };
        let ended = end(Some(b"root@13"), kept.clone(), r, chain);
        assert_eq!(ended.check_basis(ids()), Ok(()));
        assert_eq!(ended.recorded(), r);
        assert_eq!(
            end(Some(b"other"), kept.clone(), r, chain).check_basis(ids()),
            Err(LogError::InvalidBasis),
            "the head's root is the durable one"
        );
        assert_eq!(
            end(None, kept.clone(), r, chain).check_basis(ids()),
            Err(LogError::InvalidBasis)
        );
        // Forged entries.
        let forged = |d: DurableRoot| basis(Some(d)).check(d.through, &d.chain, ids());
        assert_eq!(
            forged(DurableRoot {
                seal: BatchSeal {
                    signature: Signature(writer.sign(&BatchSeal::message(segment.id, r, &chain, r))),
                    ..durable.seal
                },
                ..durable
            }),
            Err(LogError::InvalidBasis),
            "a batch seal is no durable seal"
        );
        let wrong_chain = DurableRoot {
            chain: [8; 32],
            seal: sign(&writer, r, [8; 32], r),
            ..durable
        };
        assert_eq!(
            basis(Some(wrong_chain)).check(r, &chain, ids()),
            Err(LogError::InvalidBasis),
            "not the root's chain"
        );
        let stranger = Signer::from_seed(&[43; 32]);
        assert_eq!(
            forged(DurableRoot {
                seal: sign(&stranger, r, chain, r),
                ..durable
            }),
            Err(LogError::InvalidBasis),
            "a seal from another key"
        );
        assert_eq!(
            forged(DurableRoot {
                seal: sign(&writer, r, chain, Lsn(12)),
                ..durable
            }),
            Err(LogError::InvalidBasis),
            "commit < through"
        );
        let mid = chain_fold_leaves(base, &[[1; 32], [2; 32]]);
        assert_eq!(
            forged(DurableRoot {
                through: Lsn(12),
                chain: mid,
                seal: sign(&writer, r, chain, r),
                last_masking: Lsn(12),
                ..durable
            }),
            Err(LogError::InvalidBasis),
            "through is not the seal's batch end"
        );
        assert_eq!(
            forged(DurableRoot {
                through: floor,
                chain: base,
                seal: sign(&writer, floor, base, floor),
                last_masking: Lsn(0),
                ..durable
            }),
            Err(LogError::InvalidBasis),
            "a durable root at base − 1 is the loss without one"
        );
        // A survivor at exactly `through` must hold the seal's chain.
        let agreeing = certificate(segment.id, &[(4, 13, chain)]);
        let disagreeing = certificate(segment.id, &[(4, 13, [9; 32])]);
        let with = |certificate| RootBasis::lost(&segment, certificate, evidence.clone(), Some(durable));
        assert_eq!(with(agreeing).check(r, &chain, ids()), Ok(()));
        assert_eq!(with(disagreeing).check(r, &chain, ids()), Err(LogError::InvalidFence));
        // Still a minority's certificate.
        let quorum = certificate(segment.id, &[(4, 13, chain), (5, 13, chain)]);
        assert_eq!(with(quorum).check(r, &chain, ids()), Err(LogError::InvalidFence));
        // No durable root: as before.
        let none = basis(None);
        assert_eq!(none.check(floor, &base, ids()), Ok(()));
        assert_eq!(none.sealed_at(), Some((segment.id, floor)));
        assert_eq!(none.check(r, &chain, ids()), Err(LogError::InvalidFence));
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
