//! The log contract (`IDEAL.md` §0, `docs/endgame/CONTRACT.md`).
//!
//! A database is a log: a chain of segments. Each segment has one writer key,
//! one per-segment data key `K_S` in the key home (`keys/<domain>/seg/<segment>`),
//! and three fixed members, one per zone. One register per database,
//! `head/<pool>/<hh>/<db>`, decides who writes; its compare-and-set inside
//! [`LogApi::seal`] is the only authority act, and no clock takes part in it.
//!
//! - [`LogApi::append`]: seals record payloads under `K_S` (random nonce) and
//!   appends ciphertext in one keeper round trip. Returns [`Appended`] with the
//!   ciphertext chain digest at `end`.
//! - [`LogApi::query`]: one fresh-read keeper round trip. One reader rule: a
//!   fresh read answers only from a response, received after it was invoked,
//!   from a quorum that is all unfenced and shows `commit >= target`
//!   ([`Query::answerable`]).
//! - [`LogApi::fence`]: stop appends at a quorum and recover the end `E`,
//!   re-replicated to a quorum. A minority refuses.
//! - [`LogApi::seal`]: fence and recover, prepare `next`, CAS the head.
//! - [`Checkpoint`]: the single proof that history of `db` up to `through`
//!   (with `chain`, `last_masking`) is durable in `root`, verified by one check
//!   [`Checkpoint::verify`].
//! - [`LogApi::drop_segment`]: requires a verified [`Checkpoint`] covering
//!   `through >= E(S)` on a fenced segment, deletes `K_S`, then asks keepers
//!   to drop their bytes.

use std::fmt;

use bytes::Bytes;
use sha2::{Digest, Sha256};

use crate::rules::{self, CommittedVerdict};

pub use crate::segment_keys::{
    D_SEG, Key32, L_KEY, MAX_SEGMENT_RECORDS, MemorySegmentKeys, PAYLOAD_TAG, SegmentKey,
    SegmentKeyError, SegmentKeys, ciphertext_leaf, kek_path, open_record_payload, payload_aad,
    roll_due, seal_record_payload, seal_record_payload_with_nonce, sealed_masking,
    segment_key_path,
};
pub use super::{BoxFuture, CellId, KeyDigest, Lsn, NodeId, PoolId, Record, Scope};

mod keys;
mod reference;

pub mod identity;
pub use identity::{IdentitySignature, IdentitySigner, IdentityVerifier};
pub use keys::{SignKind, Signer, signed_bytes, verify_signature};
pub use reference::{MemoryLog, MemoryLogWorld};

/// The format of segment geneses and head values this build writes and
/// reads (L8). A keeper or node refuses any format it does not know.
pub const LOG_FORMAT: u16 = 14;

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

impl DbRef {
    /// Whether `self` and `other` name the same database: the same cell and
    /// database id. The pool is placement, not identity (database ids are
    /// unique per cell and never reused, and the head register's location
    /// fixes the pool), so a checkpoint taken in one pool is a valid basis
    /// for the same database adopted into another (a pool move).
    pub fn same_database(&self, other: &DbRef) -> bool {
        self.cell == other.cell && self.db == other.db
    }
}

/// A keeper's id (the UUID of its certificate).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeeperId(pub u128);

/// One member of a segment, with the zone its certificate names. A member
/// signs its fence replies ([`SignedFenced`]) with its CA-bound identity
/// key (`SignKind::Fenced`), so the genesis names no key.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Member {
    pub keeper: KeeperId,
    pub zone: String,
}

/// A segment's id: first 16 bytes of `SHA-256("logkeeper/segment/v17\0" ‖
/// canonical header)`. Commits to every field of the genesis including the
/// predecessor digest.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SegmentId(pub u128);

impl fmt::Display for SegmentId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:032x}", self.0)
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

const SEGMENT_TAG: &[u8] = b"logkeeper/segment/v17\0";
const HEAD_TAG: &[u8] = b"logkeeper/head/v13\0";
const CHAIN_TAG: &[u8] = b"logkeeper/chain/v1\0";
const FORK_CHAIN_TAG: &[u8] = b"logkeeper/fork-chain/v1\0";

fn put_str(out: &mut Vec<u8>, value: &str) {
    let len = u8::try_from(value.len()).unwrap_or(u8::MAX);
    out.push(len);
    out.extend_from_slice(&value.as_bytes()[..usize::from(len)]);
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn put_members(out: &mut Vec<u8>, members: &[Member]) {
    out.push(u8::try_from(members.len()).unwrap_or(u8::MAX));
    for member in members.iter().take(usize::from(u8::MAX)) {
        out.extend_from_slice(&member.keeper.0.to_be_bytes());
        put_str(out, &member.zone);
    }
}

/// Canonical bytes of a database reference: cell, pool (u8 length, UTF-8), db u128.
pub fn put_db(out: &mut Vec<u8>, db: &DbRef) {
    put_str(out, db.cell.as_str());
    put_str(out, db.pool.as_str());
    out.extend_from_slice(&db.db.0.to_be_bytes());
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

/// Fixed-size commitment to a segment's genesis: every field of
/// [`SegmentGenesis`] with `predecessor` summarized as its SHA-256
/// `predecessor_digest`. Carried inside [`CheckpointEvidence`] so checkpoints
/// stay O(1) size across unlimited parks, wakes and daily `D_seg` rolls, while
/// cryptographically binding `id`, `db`, `segment_key`, `base`, `members`,
/// `masking_base` and `predecessor_digest`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SegmentHeader {
    pub format: u16,
    pub db: DbRef,
    pub writer: KeyDigest,
    pub writer_node: NodeId,
    pub segment_key: [u8; 32],
    pub base: Lsn,
    /// `SHA-256` of the canonical [`Predecessor`] bytes.
    pub predecessor_digest: Digest32,
    pub members: Vec<Member>,
    pub masking_base: Lsn,
    pub nonce: u128,
}

impl SegmentHeader {
    pub fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.format.to_be_bytes());
        put_db(out, &self.db);
        out.extend_from_slice(&self.writer);
        out.extend_from_slice(&self.writer_node.0.to_be_bytes());
        out.extend_from_slice(&self.segment_key);
        out.extend_from_slice(&self.base.0.to_be_bytes());
        out.extend_from_slice(&self.predecessor_digest);
        put_members(out, &self.members);
        out.extend_from_slice(&self.masking_base.0.to_be_bytes());
        out.extend_from_slice(&self.nonce.to_be_bytes());
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256);
        self.put(&mut out);
        out
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        Some(Self {
            format: input.u16()?,
            db: input.db()?,
            writer: input.array()?,
            writer_node: NodeId(input.u128()?),
            segment_key: input.array()?,
            base: Lsn(input.u64()?),
            predecessor_digest: input.array()?,
            members: input.members()?,
            masking_base: Lsn(input.u64()?),
            nonce: input.u128()?,
        })
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes);
        let header = Self::read(&mut input)?;
        input.0.is_empty().then_some(header)
    }

    /// First 16 bytes of `SHA-256("logkeeper/segment/v17\0" ‖ canonical header)`.
    pub fn id(&self) -> SegmentId {
        let mut hasher = Sha256::new();
        hasher.update(SEGMENT_TAG);
        hasher.update(self.bytes());
        let digest = hasher.finalize();
        let mut id = [0; 16];
        id.copy_from_slice(&digest[..16]);
        SegmentId(u128::from_be_bytes(id))
    }

    /// Shape check: known format, `1 <= base < u64::MAX`, three distinct
    /// keepers in three distinct non-empty zones, `masking_base < base`.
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
        self.format == LOG_FORMAT
            && self.base.0 >= 1
            && self.base.0 < u64::MAX
            && zones_distinct
            && self.masking_base.0 < self.base.0
    }

    /// Highest position a fence can find on an empty segment (`base - 1`).
    pub fn predecessor_end(&self) -> Lsn {
        Lsn(self.base.0 - 1)
    }

    pub fn is_member(&self, keeper: KeeperId) -> bool {
        self.members.iter().any(|m| m.keeper == keeper)
    }
}

/// The single proof that history of `db` through `through` (with chain digest
/// `chain` and `last_masking`) is durable in the root object digesting to
/// `root` (`IDEAL.md` §0.2, Design Partner Ruling 2). Verified by [`Checkpoint::verify`].
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Checkpoint {
    pub db: DbRef,
    pub through: Lsn,
    pub chain: Digest32,
    /// `root_digest` of the root reference bytes.
    pub root: Digest32,
    /// The history's `last_masking` at `through` (Ruling 2).
    pub last_masking: Lsn,
    pub evidence: CheckpointEvidence,
}

/// Cryptographic evidence backing a [`Checkpoint`].
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CheckpointEvidence {
    /// The segment writer's batch seal (`SignKind::Batch`) at exactly
    /// `through` with `commit >= through` (flush root of a Hot segment).
    Committed {
        genesis: SegmentHeader,
        batch_seal: BatchSeal,
    },
    /// A quorum fence certificate of `genesis` whose max accepted `E == through`
    /// and chain equals `chain` (parked or ended segment).
    Sealed {
        genesis: SegmentHeader,
        fence_certificate: FenceCertificate,
    },
}

/// Why [`Checkpoint::verify`] or [`Checkpoint::verify_evidence`] refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckpointError {
    /// The header is not well formed, or `last_masking` is outside
    /// `[masking_base, through]`, or `through < base` for a committed one.
    Malformed,
    /// `genesis.db != self.db` (the checkpoint's evidence is about another
    /// segment scope, pool included).
    WrongDb,
    /// The batch seal does not verify under `genesis.segment_key`
    /// with [`SignKind::Batch`].
    BadSignature,
    /// The seal's `last` or `chain` is not the checkpoint's.
    SealMismatch,
    /// The seal's `commit < through`.
    Uncommitted,
    /// The fence certificate is not a valid quorum whose `E == through`
    /// with chain `chain`.
    BadQuorum,
    /// The root object could not be fetched.
    RootUnavailable,
    /// The fetched root's db, digest, `through` or chain is not the
    /// checkpoint's.
    RootMismatch,
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for CheckpointError {}

impl From<CheckpointError> for LogError {
    fn from(error: CheckpointError) -> Self {
        match error {
            CheckpointError::RootUnavailable => LogError::RootUnavailable,
            CheckpointError::BadQuorum => LogError::InvalidFence,
            _ => LogError::InvalidBasis,
        }
    }
}

impl Checkpoint {
    /// Constructs a `Sealed` checkpoint from a fenced segment.
    pub fn sealed(
        segment: &SegmentRef,
        through: Lsn,
        chain: Digest32,
        root: Digest32,
        last_masking: Lsn,
        fence_certificate: FenceCertificate,
    ) -> Self {
        Self {
            db: segment.genesis.db.clone(),
            through,
            chain,
            root,
            last_masking,
            evidence: CheckpointEvidence::Sealed {
                genesis: segment.genesis.header(),
                fence_certificate,
            },
        }
    }

    /// Constructs a `Committed` checkpoint from a writer's `SignKind::Checkpoint` seal.
    pub fn committed(
        segment: &SegmentRef,
        through: Lsn,
        chain: Digest32,
        root: Digest32,
        last_masking: Lsn,
        batch_seal: BatchSeal,
    ) -> Self {
        Self {
            db: segment.genesis.db.clone(),
            through,
            chain,
            root,
            last_masking,
            evidence: CheckpointEvidence::Committed {
                genesis: segment.genesis.header(),
                batch_seal,
            },
        }
    }

    /// Constructs a `Committed` checkpoint from a segment's header and a seal
    /// its writer produced earlier — typically [`LogApi::committed_seal`],
    /// captured by the caller with a pending cut while that writer was alive.
    /// Anyone holding the header (e.g. a successor writer after failover,
    /// from the predecessor walk) can build it; it verifies under
    /// [`Self::verify`] iff `seal.last == through`, `seal.chain == chain`,
    /// `seal.commit >= through`, and the seal verifies under
    /// `header.segment_key`. Same as [`Self::committed`] with
    /// `segment.genesis.header()`.
    pub fn committed_from(
        header: SegmentHeader,
        through: Lsn,
        chain: Digest32,
        root: Digest32,
        last_masking: Lsn,
        seal: BatchSeal,
    ) -> Self {
        Self {
            db: header.db.clone(),
            through,
            chain,
            root,
            last_masking,
            evidence: CheckpointEvidence::Committed {
                genesis: header,
                batch_seal: seal,
            },
        }
    }

    /// The segment header named by this checkpoint's evidence.
    pub fn genesis(&self) -> &SegmentHeader {
        match &self.evidence {
            CheckpointEvidence::Committed { genesis, .. }
            | CheckpointEvidence::Sealed { genesis, .. } => genesis,
        }
    }

    /// Whether `root` (a root reference's bytes) digests to `self.root`.
    pub fn names(&self, root: &[u8]) -> bool {
        root_digest(root) == self.root
    }

    /// Verifies the cryptographic evidence without fetching the root object
    /// (used by keepers at genesis time, and as the first step of [`Self::verify`]):
    /// - `genesis.well_formed()` and `genesis.db == self.db`;
    /// - `genesis.masking_base <= self.last_masking <= self.through`;
    /// - for `Committed`: `genesis.base <= self.through`, `batch_seal.last == self.through`,
    ///   `batch_seal.chain == self.chain`, `batch_seal.commit >= self.through`, and
    ///   `batch_seal` verifies under `genesis.segment_key` with `SignKind::Checkpoint`;
    /// - for `Sealed`: quorum `fence_certificate` admits `(self.through, self.chain)`.
    pub fn verify_evidence(&self, verifier: &dyn IdentityVerifier) -> Result<(), CheckpointError> {
        let genesis = self.genesis();
        if !genesis.well_formed()
            || self.last_masking < genesis.masking_base
            || self.last_masking > self.through
        {
            return Err(CheckpointError::Malformed);
        }
        if genesis.db != self.db {
            return Err(CheckpointError::WrongDb);
        }
        match &self.evidence {
            CheckpointEvidence::Committed {
                genesis,
                batch_seal,
            } => {
                let seal_valid =
                    self.through >= genesis.base && batch_seal.verifies_batch(genesis);
                match rules::committed_verdict(
                    self.through.0,
                    genesis.base.0,
                    seal_valid,
                    batch_seal.last.0,
                    batch_seal.chain == self.chain,
                    batch_seal.commit.0,
                ) {
                    CommittedVerdict::Accepted => Ok(()),
                    CommittedVerdict::BelowBase => Err(CheckpointError::Malformed),
                    CommittedVerdict::BadSignature => Err(CheckpointError::BadSignature),
                    CommittedVerdict::SealMismatch => Err(CheckpointError::SealMismatch),
                    CommittedVerdict::Uncommitted => Err(CheckpointError::Uncommitted),
                }
            }
            CheckpointEvidence::Sealed {
                genesis,
                fence_certificate,
            } => fence_certificate
                .admits_for(
                    genesis.id(),
                    genesis.predecessor_end(),
                    &genesis.members,
                    self.through,
                    &self.chain,
                    false,
                    verifier,
                )
                .map_err(|_| CheckpointError::BadQuorum),
        }
    }

    /// The single checkpoint check (`IDEAL.md` §0.2):
    /// 1. verifies the signature under `genesis.segment_key` (`SignKind::Checkpoint`)
    ///    or the quorum fence certificate, and `genesis.db == self.db`;
    /// 2. fetches `self.root` via `fetch` (`RootUnavailable` if absent) and checks
    ///    that its `db`, digest, `through`, and `chain` match (`RootMismatch` otherwise).
    pub fn verify(
        &self,
        verifier: &dyn IdentityVerifier,
        fetch: &dyn RootFetch,
    ) -> Result<FetchedRoot, CheckpointError> {
        self.verify_evidence(verifier)?;
        let fetched = fetch
            .fetch_root(&self.db, &self.root)
            .ok_or(CheckpointError::RootUnavailable)?;
        if fetched.db == self.db
            && root_digest(&fetched.bytes) == self.root
            && fetched.through == self.through
            && fetched.chain == self.chain
        {
            Ok(fetched)
        } else {
            Err(CheckpointError::RootMismatch)
        }
    }

    /// Canonical bytes: db, through u64, chain 32, root 32, last_masking u64,
    /// evidence (u8 0 Committed: header, batch_seal | u8 1 Sealed: header, fence_certificate).
    pub fn put(&self, out: &mut Vec<u8>) {
        put_db(out, &self.db);
        out.extend_from_slice(&self.through.0.to_be_bytes());
        out.extend_from_slice(&self.chain);
        out.extend_from_slice(&self.root);
        out.extend_from_slice(&self.last_masking.0.to_be_bytes());
        match &self.evidence {
            CheckpointEvidence::Committed {
                genesis,
                batch_seal,
            } => {
                out.push(0);
                genesis.put(out);
                batch_seal.put(out);
            }
            CheckpointEvidence::Sealed {
                genesis,
                fence_certificate,
            } => {
                out.push(1);
                genesis.put(out);
                fence_certificate.put(out);
            }
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256);
        self.put(&mut out);
        out
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        let db = input.db()?;
        let through = Lsn(input.u64()?);
        let chain = input.array()?;
        let root = input.array()?;
        let last_masking = Lsn(input.u64()?);
        let evidence = match input.u8()? {
            0 => CheckpointEvidence::Committed {
                genesis: SegmentHeader::read(input)?,
                batch_seal: BatchSeal::read(input)?,
            },
            1 => CheckpointEvidence::Sealed {
                genesis: SegmentHeader::read(input)?,
                fence_certificate: FenceCertificate::read(input)?,
            },
            _ => return None,
        };
        Some(Self {
            db,
            through,
            chain,
            root,
            last_masking,
            evidence,
        })
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes);
        let cp = Self::read(&mut input)?;
        input.0.is_empty().then_some(cp)
    }
}

/// The deterministic initial chain seed of a fork child cut at `cap` over
/// `parent` (`SHA-256("logkeeper/fork-chain/v1\0" ‖ parent.bytes() ‖ cap)`).
///
/// Design partner ruling (1): a fork child's log starts a fresh chain at its
/// genesis, seeded by `H(parent checkpoint, cap)`. The cap is only a read
/// filter: there is no chain value at the cap, and inherited records are
/// proved through the parent checkpoint with `p <= cap`.
pub fn fork_chain(parent: &Checkpoint, cap: Lsn) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update(FORK_CHAIN_TAG);
    hasher.update(parent.bytes());
    hasher.update(cap.0.to_be_bytes());
    hasher.finalize().into()
}

/// What a segment continues (`IDEAL.md` §0.2).
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Predecessor {
    /// First segment of a database woken from `Cold{Empty}`.
    Empty,
    /// Waking from a parked `Cold` head whose basis is a [`Checkpoint`].
    Checkpoint(Box<Checkpoint>),
    /// Waking from a `Cold` head whose basis is `Fork`, `Reroot`, or `Lost`.
    Root {
        digest: Digest32,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
    },
    /// Continuing a sealed segment: `base = end + 1`. `checkpoint` is the
    /// optional handover checkpoint carried from `Next::Hot.checkpoint`.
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

impl Predecessor {
    pub fn put(&self, out: &mut Vec<u8>) {
        match self {
            Predecessor::Empty => out.push(0),
            Predecessor::Checkpoint(cp) => {
                out.push(1);
                cp.put(out);
            }
            Predecessor::Root {
                digest,
                through,
                chain,
                basis,
            } => {
                out.push(2);
                out.extend_from_slice(digest);
                out.extend_from_slice(&through.0.to_be_bytes());
                out.extend_from_slice(chain);
                basis.put(out);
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
                out.push(3);
                out.extend_from_slice(&id.0.to_be_bytes());
                out.extend_from_slice(&base.0.to_be_bytes());
                out.extend_from_slice(&end.0.to_be_bytes());
                put_members(out, members);
                out.extend_from_slice(chain);
                match seal {
                    None => out.push(0),
                    Some(seal) => {
                        out.push(1);
                        seal.put(out);
                    }
                }
                fence.put(out);
                match checkpoint {
                    None => out.push(0),
                    Some(cp) => {
                        out.push(1);
                        cp.put(out);
                    }
                }
            }
        }
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.put(&mut out);
        out
    }

    pub fn digest(&self) -> Digest32 {
        Sha256::digest(self.bytes()).into()
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        match input.u8()? {
            0 => Some(Predecessor::Empty),
            1 => Some(Predecessor::Checkpoint(Box::new(Checkpoint::read(input)?))),
            2 => Some(Predecessor::Root {
                digest: input.array()?,
                through: Lsn(input.u64()?),
                chain: input.array()?,
                basis: RootBasis::read(input)?,
            }),
            3 => Some(Predecessor::Segment {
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
            }),
            _ => None,
        }
    }
}

/// A segment's genesis. Created at the members before any head names the
/// segment; keepers check scope, shape, and predecessor evidence.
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
    pub nonce: u128,
}

impl SegmentGenesis {
    /// Fixed-size header committing to every field including `predecessor.digest()`.
    pub fn header(&self) -> SegmentHeader {
        SegmentHeader {
            format: self.format,
            db: self.db.clone(),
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
        Some(Self {
            format: input.u16()?,
            db: input.db()?,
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

/// A record's leaf digest: plain `SHA-256` over the sealed record bytes
/// `masking u8 ‖ nonce ‖ ct ‖ tag` (`ciphertext_leaf(&record.bytes)`,
/// `IDEAL.md` §0.1). It binds `record.masking` only through `bytes[0]`: check
/// [`Record::masking_matches_sealed`] wherever the bit is trusted.
pub fn leaf_digest(record: &Record) -> Digest32 {
    ciphertext_leaf(&record.bytes)
}

/// A segment's chain digest at `base - 1`: `SHA-256("logkeeper/chain/v1\0" ‖
/// segment id)`.
pub fn chain_base(segment: SegmentId) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update(CHAIN_TAG);
    hasher.update(segment.0.to_be_bytes());
    hasher.finalize().into()
}

/// The chain digest of the empty history (`Head::Cold.chain` after `create`,
/// `through = 0`).
pub const EMPTY_CHAIN: Digest32 = [0; 32];

/// The chain digest after `records`, laid in order after `start`.
pub fn chain_fold<'a>(start: Digest32, records: impl IntoIterator<Item = &'a Record>) -> Digest32 {
    records
        .into_iter()
        .fold(start, |chain, record| chain_step(&chain, record))
}

/// The chain digest at `p` from `p - 1` and the record at `p`:
/// `SHA-256(chain(p - 1) ‖ leaf_digest(record))`.
pub fn chain_step(previous: &Digest32, record: &Record) -> Digest32 {
    chain_link(previous, &leaf_digest(record))
}

/// The chain digest after `leaves`, laid in order after `start`.
pub fn chain_fold_leaves(start: Digest32, leaves: &[Digest32]) -> Digest32 {
    leaves
        .iter()
        .fold(start, |chain, leaf| chain_link(&chain, leaf))
}

/// `SHA-256(previous ‖ leaf)`.
pub fn chain_link(previous: &Digest32, leaf: &Digest32) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update(previous);
    hasher.update(leaf);
    hasher.finalize().into()
}

/// The segment writer's Ed25519 signature over `(segment, last, chain, commit)`.
/// Signed with [`SignKind::Batch`] for append/beacon batches, and with
/// [`SignKind::Checkpoint`] for [`CheckpointEvidence::Committed`].
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BatchSeal {
    pub last: Lsn,
    pub chain: Digest32,
    pub commit: Lsn,
    pub signature: Signature,
}

/// Size of a [`BatchSeal`]'s canonical bytes.
pub const BATCH_SEAL_BYTES: usize = 8 + 32 + 8 + 64;

impl BatchSeal {
    /// Canonical payload bytes (without the [`SignKind`] prefix):
    /// `segment u128 ‖ last u64 ‖ chain 32 ‖ commit u64`.
    pub fn payload(segment: SegmentId, last: Lsn, chain: &Digest32, commit: Lsn) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + 8 + 32 + 8);
        out.extend_from_slice(&segment.0.to_be_bytes());
        out.extend_from_slice(&last.0.to_be_bytes());
        out.extend_from_slice(chain);
        out.extend_from_slice(&commit.0.to_be_bytes());
        out
    }

    /// Signs a batch, beacon, or committed-checkpoint seal with [`SignKind::Batch`].
    pub fn sign_batch(
        signer: &Signer,
        segment: SegmentId,
        last: Lsn,
        chain: Digest32,
        commit: Lsn,
    ) -> Self {
        let payload = Self::payload(segment, last, &chain, commit);
        Self {
            last,
            chain,
            commit,
            signature: Signature(signer.sign(SignKind::Batch, &payload)),
        }
    }

    /// Whether this seal verifies under `genesis.segment_key` for `genesis.id()`
    /// with [`SignKind::Batch`].
    pub fn verifies_batch(&self, genesis: &SegmentHeader) -> bool {
        let payload = Self::payload(genesis.id(), self.last, &self.chain, self.commit);
        verify_signature(&genesis.segment_key, SignKind::Batch, &payload, &self.signature.0)
    }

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

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes);
        let seal = Self::read(&mut input)?;
        input.0.is_empty().then_some(seal)
    }
}

/// One keeper's signed fence reply under its CA-bound identity (`SignKind::Fenced`).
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
    /// `segment u128 ‖ keeper u128 ‖ accepted u64 ‖ chain 32 ‖ at_ms u64`.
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
            signature: signer.sign(SignKind::Fenced, &message)?,
        })
    }

    pub fn verifies(&self, segment: SegmentId, verifier: &dyn IdentityVerifier) -> bool {
        let message = Self::message(segment, self.keeper, self.accepted, &self.chain, self.at_ms);
        verifier.verify_identity(
            self.keeper,
            self.at_ms,
            SignKind::Fenced,
            &message,
            &self.signature,
        )
    }
}

/// A quorum's signed fence replies: `E` is their max `accepted`, with its chain.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FenceCertificate {
    pub replies: Vec<SignedFenced>,
}

impl FenceCertificate {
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

    pub fn check(
        &self,
        segment: &SegmentRef,
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<(Lsn, Digest32, bool)> {
        self.check_for(
            segment.id,
            segment.genesis.predecessor_end(),
            &segment.genesis.members,
            verifier,
        )
    }

    pub fn check_for(
        &self,
        id: SegmentId,
        predecessor_end: Lsn,
        members: &[Member],
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<(Lsn, Digest32, bool)> {
        let base_chain = chain_base(id);
        let members: Vec<u128> = members.iter().map(|m| m.keeper.0).collect();
        let keepers: Vec<u128> = self.replies.iter().map(|r| r.keeper.0).collect();
        let accepted: Vec<u64> = self.replies.iter().map(|r| r.accepted.0).collect();
        let chains: Vec<Digest32> = self.replies.iter().map(|r| r.chain).collect();
        let verified: Vec<bool> = self.replies.iter().map(|r| r.verifies(id, verifier)).collect();
        let end = rules::fence_end(
            &members,
            &keepers,
            &accepted,
            &chains,
            &verified,
            predecessor_end.0,
            &base_chain,
            QUORUM,
        )
        .ok_or(LogError::InvalidFence)?;
        let chain = end.at.map_or(base_chain, |k| self.replies[k].chain);
        Ok((Lsn(end.end), chain, end.quorum))
    }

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
            segment.genesis.predecessor_end(),
            &segment.genesis.members,
            end,
            chain,
            lost,
            verifier,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn admits_for(
        &self,
        id: SegmentId,
        predecessor_end: Lsn,
        members: &[Member],
        end: Lsn,
        chain: &Digest32,
        lost: bool,
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<()> {
        let (max, at, quorum) = self.check_for(id, predecessor_end, members, verifier)?;
        let ok = rules::certificate_admits(
            lost,
            quorum,
            end.0,
            max.0,
            *chain == at,
            predecessor_end.0,
            lost && *chain == chain_base(id),
        );
        if ok {
            Ok(())
        } else {
            Err(LogError::InvalidFence)
        }
    }

    pub fn end(&self) -> Option<(Lsn, Digest32)> {
        self.replies
            .iter()
            .max_by_key(|r| r.accepted)
            .map(|r| (r.accepted, r.chain))
    }
}

/// What survived a declared loss (Design Partner Ruling 5): the database's
/// newest [`Checkpoint`], or—if the database never produced a checkpoint—its
/// birth basis (`Empty` for a created database, or `Fork` for a fork child).
/// Declared loss is never refused for being unrooted.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DurablePoint {
    /// Created empty, lost before any checkpoint.
    Empty,
    /// Fork child, lost before any checkpoint of its own.
    Fork {
        parent: Box<Checkpoint>,
        cap: Lsn,
    },
    /// Newest durable checkpoint of the database before the loss.
    Checkpoint(Box<Checkpoint>),
}

impl DurablePoint {
    pub fn checkpoint(&self) -> Option<&Checkpoint> {
        match self {
            DurablePoint::Checkpoint(cp) => Some(cp),
            _ => None,
        }
    }

    pub fn put(&self, out: &mut Vec<u8>) {
        match self {
            DurablePoint::Empty => out.push(0),
            DurablePoint::Fork { parent, cap } => {
                out.push(1);
                parent.put(out);
                out.extend_from_slice(&cap.0.to_be_bytes());
            }
            DurablePoint::Checkpoint(cp) => {
                out.push(2);
                cp.put(out);
            }
        }
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        match input.u8()? {
            0 => Some(DurablePoint::Empty),
            1 => Some(DurablePoint::Fork {
                parent: Box::new(Checkpoint::read(input)?),
                cap: Lsn(input.u64()?),
            }),
            2 => Some(DurablePoint::Checkpoint(Box::new(Checkpoint::read(input)?))),
            _ => None,
        }
    }
}

/// Every root carries a non-optional basis (`IDEAL.md` §0.2, Ruling 4):
/// `Empty`, `Checkpoint`, `Fork`, `Reroot`, or `Lost`. Nothing else.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RootBasis {
    /// `create`'s empty root only: `through = 0`, [`EMPTY_CHAIN`], `last_masking = 0`.
    Empty,
    /// A root backed by one [`Checkpoint`] (parked or ended head, or flush root).
    Checkpoint(Box<Checkpoint>),
    /// A fork child's root (Rulings 1 & 2): `through = cap <= parent.through`,
    /// `chain = fork_chain(parent, cap)`, `last_masking = min(parent.last_masking, cap)`.
    Fork {
        parent: Box<Checkpoint>,
        cap: Lsn,
    },
    /// Cold-to-cold re-root folding `>= 1` leaf onto `prev`. Repeated cold
    /// re-roots append leaves onto the same `prev` checkpoint without nesting.
    Reroot {
        prev: Box<Checkpoint>,
        leaves: Vec<Digest32>,
    },
    /// Declared loss (`End { lost: true }` and any pool-move successor adopting
    /// it): the durable point that survived (newest checkpoint, or birth basis
    /// `Empty`/`Fork` if never flushed, Ruling 5) plus operator [`LossEvidence`].
    Lost {
        durable: DurablePoint,
        evidence: LossEvidence,
    },
}

/// Whether `evidence` names more than `MEMBERS − QUORUM` distinct keepers,
/// so no quorum can still answer.
pub fn has_quorum_loss(evidence: &LossEvidence) -> bool {
    evidence.has_quorum_loss()
}

fn check_checkpoint(
    cp: &Checkpoint,
    verifier: &dyn IdentityVerifier,
    fetch: Option<&dyn RootFetch>,
    fork_error: bool,
) -> LogResult<()> {
    let result = match fetch {
        Some(fetch) => cp.verify(verifier, fetch).map(|_| ()),
        None => cp.verify_evidence(verifier),
    };
    result.map_err(|e| match (fork_error, e) {
        (true, CheckpointError::RootMismatch) => LogError::ForkParent,
        (_, e) => e.into(),
    })
}

impl RootBasis {
    /// Checks that this basis admits `(db, through, chain, last_masking)` and,
    /// when `root` is present, its digest. When `fetch` is `Some`, also runs
    /// [`Checkpoint::verify`] (root fetch); when `None` (keepers at genesis),
    /// runs [`Checkpoint::verify_evidence`].
    #[allow(clippy::too_many_arguments)]
    pub fn check(
        &self,
        db: &DbRef,
        through: Lsn,
        chain: &Digest32,
        last_masking: Lsn,
        root: Option<&[u8]>,
        verifier: &dyn IdentityVerifier,
        fetch: Option<&dyn RootFetch>,
    ) -> LogResult<()> {
        match self {
            RootBasis::Empty => {
                if through.0 == 0 && *chain == EMPTY_CHAIN && last_masking.0 == 0 {
                    Ok(())
                } else {
                    Err(LogError::InvalidBasis)
                }
            }
            RootBasis::Checkpoint(cp) => {
                if !cp.db.same_database(db)
                    || cp.through != through
                    || cp.chain != *chain
                    || cp.last_masking != last_masking
                    || root.is_some_and(|r| !cp.names(r))
                {
                    return Err(LogError::InvalidBasis);
                }
                if root.is_some() {
                    check_checkpoint(cp, verifier, fetch, false)
                } else {
                    check_checkpoint(cp, verifier, None, false)
                }
            }
            RootBasis::Fork { parent, cap } => {
                if *cap > parent.through
                    || through != *cap
                    || *chain != fork_chain(parent, *cap)
                    || last_masking != parent.last_masking.min(*cap)
                {
                    return Err(LogError::InvalidBasis);
                }
                check_checkpoint(parent, verifier, fetch, true)
            }
            RootBasis::Reroot { prev, leaves } => {
                if !prev.db.same_database(db) || leaves.is_empty() {
                    return Err(LogError::InvalidBasis);
                }
                let folded = u64::try_from(leaves.len()).ok();
                if folded.and_then(|n| prev.through.0.checked_add(n)) != Some(through.0)
                    || chain_fold_leaves(prev.chain, leaves) != *chain
                    || last_masking < prev.last_masking
                    || last_masking > through
                {
                    return Err(LogError::InvalidBasis);
                }
                check_checkpoint(prev, verifier, fetch, false)
            }
            RootBasis::Lost { durable, evidence } => {
                if !evidence.has_quorum_loss() {
                    return Err(LogError::UnprovenLoss);
                }
                match durable {
                    DurablePoint::Empty => {
                        if through.0 == 0 && *chain == EMPTY_CHAIN && last_masking.0 == 0 {
                            Ok(())
                        } else {
                            Err(LogError::InvalidBasis)
                        }
                    }
                    DurablePoint::Fork { parent, cap } => {
                        if *cap > parent.through
                            || through != *cap
                            || *chain != fork_chain(parent, *cap)
                            || last_masking != parent.last_masking.min(*cap)
                        {
                            return Err(LogError::InvalidBasis);
                        }
                        check_checkpoint(parent, verifier, fetch, true)
                    }
                    DurablePoint::Checkpoint(cp) => {
                        if !cp.db.same_database(db)
                            || cp.through != through
                            || cp.chain != *chain
                            || cp.last_masking != last_masking
                            || root.is_some_and(|r| !cp.names(r))
                        {
                            return Err(LogError::InvalidBasis);
                        }
                        check_checkpoint(cp, verifier, fetch, false)
                    }
                }
            }
        }
    }

    pub fn is_lost(&self) -> bool {
        matches!(self, RootBasis::Lost { .. })
    }

    /// The checkpoint carried directly by this basis, if any.
    pub fn checkpoint(&self) -> Option<&Checkpoint> {
        match self {
            RootBasis::Checkpoint(cp) => Some(cp),
            RootBasis::Lost {
                durable: DurablePoint::Checkpoint(cp),
                ..
            } => Some(cp),
            _ => None,
        }
    }

    /// Builds a `Reroot` basis for a `Cold -> Cold` transition folding `leaves`
    /// onto `prev_basis`. Collapses chained re-roots onto the same `prev`
    /// checkpoint. Refuses `Empty` or `Fork` (no checkpoint of this database yet).
    pub fn fold(
        prev_through: Lsn,
        prev_chain: Digest32,
        prev_basis: &RootBasis,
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
        let (prev, mut all_leaves) = match prev_basis {
            RootBasis::Checkpoint(cp) => (cp.clone(), Vec::new()),
            RootBasis::Reroot { prev, leaves: prior } => (prev.clone(), prior.clone()),
            RootBasis::Lost {
                durable: DurablePoint::Checkpoint(cp),
                ..
            } => (cp.clone(), Vec::new()),
            RootBasis::Empty | RootBasis::Fork { .. } | RootBasis::Lost { .. } => {
                return Err(LogError::InvalidBasis);
            }
        };
        all_leaves.extend(leaves);
        Ok(RootBasis::Reroot {
            prev,
            leaves: all_leaves,
        })
    }

    pub fn put(&self, out: &mut Vec<u8>) {
        match self {
            RootBasis::Empty => out.push(0),
            RootBasis::Checkpoint(cp) => {
                out.push(1);
                cp.put(out);
            }
            RootBasis::Fork { parent, cap } => {
                out.push(2);
                parent.put(out);
                out.extend_from_slice(&cap.0.to_be_bytes());
            }
            RootBasis::Reroot { prev, leaves } => {
                out.push(3);
                prev.put(out);
                out.extend_from_slice(
                    &u32::try_from(leaves.len())
                        .unwrap_or(u32::MAX)
                        .to_be_bytes(),
                );
                for leaf in leaves {
                    out.extend_from_slice(leaf);
                }
            }
            RootBasis::Lost { durable, evidence } => {
                out.push(4);
                durable.put(out);
                out.push(u8::try_from(evidence.keepers.len()).unwrap_or(u8::MAX));
                for keeper in evidence.keepers.iter().take(usize::from(u8::MAX)) {
                    out.extend_from_slice(&keeper.0.to_be_bytes());
                }
                put_bytes(out, &evidence.statement);
            }
        }
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        match input.u8()? {
            0 => Some(RootBasis::Empty),
            1 => Some(RootBasis::Checkpoint(Box::new(Checkpoint::read(input)?))),
            2 => Some(RootBasis::Fork {
                parent: Box::new(Checkpoint::read(input)?),
                cap: Lsn(input.u64()?),
            }),
            3 => {
                let prev = Box::new(Checkpoint::read(input)?);
                let count = input.u32()? as usize;
                if count > input.0.len() / 32 {
                    return None;
                }
                let leaves = (0..count).map(|_| input.array()).collect::<Option<_>>()?;
                Some(RootBasis::Reroot { prev, leaves })
            }
            4 => {
                let durable = DurablePoint::read(input)?;
                let count = usize::from(input.u8()?);
                let keepers = (0..count)
                    .map(|_| Some(KeeperId(input.u128()?)))
                    .collect::<Option<_>>()?;
                let len = input.u32()? as usize;
                let evidence = LossEvidence {
                    keepers,
                    statement: Bytes::copy_from_slice(input.take(len)?),
                };
                Some(RootBasis::Lost { durable, evidence })
            }
            _ => None,
        }
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Cursor(bytes);
        let basis = Self::read(&mut input)?;
        input.0.is_empty().then_some(basis)
    }

    pub fn decode_prefix(bytes: &[u8]) -> Option<(Self, &[u8])> {
        let mut input = Cursor(bytes);
        let basis = Self::read(&mut input)?;
        Some((basis, input.0))
    }
}

/// SHA-256 of a root reference's bytes.
pub fn root_digest(root: &[u8]) -> [u8; 32] {
    Sha256::digest(root).into()
}

/// An immutable root fetched through [`RootFetch`]: its reference bytes
/// (digesting to the checkpoint's `root`), and decoded by the caller: its
/// `db`, `through`, `chain`, and `basis`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedRoot {
    pub bytes: Bytes,
    pub db: DbRef,
    pub through: Lsn,
    pub chain: Digest32,
    pub basis: RootBasis,
}

/// Fetches an immutable root object by `(db, root_digest)` for
/// [`Checkpoint::verify`]. Synchronous: backed by a cache or blocking read.
pub trait RootFetch: Send + Sync {
    fn fetch_root(&self, db: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot>;
}

/// Fetches nothing: every [`Checkpoint::verify`] fails closed with `RootUnavailable`.
pub struct NoRoots;

impl RootFetch for NoRoots {
    fn fetch_root(&self, _db: &DbRef, _digest: &[u8; 32]) -> Option<FetchedRoot> {
        None
    }
}

/// The value of a database's head register (`head/<pool>/<hh>/<db>`).
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Head {
    /// Awake: one segment, one writer.
    Hot {
        segment: SegmentId,
        writer: KeyDigest,
        genesis: SegmentGenesis,
    },
    /// Parked: no keeper holds anything for the database.
    Cold {
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
    },
    /// Terminal.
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
    pub fn hot(genesis: SegmentGenesis) -> Self {
        Head::Hot {
            segment: genesis.id(),
            writer: genesis.writer,
            genesis,
        }
    }

    pub fn segment(&self) -> Option<SegmentRef> {
        match self {
            Head::Hot { genesis, .. } => Some(SegmentRef::new(genesis.clone())),
            _ => None,
        }
    }

    /// The checkpoint recorded in a `Cold` or `End` head's basis, if any.
    pub fn checkpoint(&self) -> Option<&Checkpoint> {
        match self {
            Head::Cold { basis, .. } | Head::End { basis, .. } => basis.checkpoint(),
            Head::Hot { .. } => None,
        }
    }

    /// Verifies a `Cold` or `End` head's basis against `db`, `through`/`end`,
    /// `chain`, `last_masking`, `root`, and `lost`.
    pub fn check_basis(
        &self,
        db: &DbRef,
        verifier: &dyn IdentityVerifier,
        fetch: Option<&dyn RootFetch>,
    ) -> LogResult<()> {
        match self {
            Head::Hot { .. } => Ok(()),
            Head::Cold {
                root,
                through,
                chain,
                basis,
                last_masking,
            } => basis.check(db, *through, chain, *last_masking, Some(root), verifier, fetch),
            Head::End {
                end,
                root,
                chain,
                basis,
                lost,
                last_masking,
                ..
            } => {
                if *lost != basis.is_lost() {
                    return Err(LogError::UnprovenLoss);
                }
                if matches!(
                    basis,
                    RootBasis::Lost {
                        durable: DurablePoint::Checkpoint(_),
                        ..
                    }
                ) && root.is_none()
                {
                    return Err(LogError::InvalidBasis);
                }
                basis.check(
                    db,
                    *end,
                    chain,
                    *last_masking,
                    root.as_deref(),
                    verifier,
                    fetch,
                )
            }
        }
    }

    pub fn recorded(&self) -> Lsn {
        match self {
            Head::Hot { genesis, .. } => genesis.predecessor_end(),
            Head::Cold { through, .. } => *through,
            Head::End { end, .. } => *end,
        }
    }
}

/// A head register version, strictly rising by one per CAS.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HeadVersion(pub u64);

/// The canonical bytes stored in `head/<pool>/<hh>/<db>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HeadRecord {
    pub db: DbRef,
    pub version: HeadVersion,
    pub nonce: u128,
    pub head: Head,
}

impl HeadRecord {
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
                    basis: RootBasis::read(&mut input)?,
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
                basis: RootBasis::read(&mut input)?,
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

/// What a seal installs (`IDEAL.md` §0.2, Rulings 3 & 5).
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Next {
    /// A new segment with `base = E + 1`. `checkpoint` (from `Hot` only,
    /// Ruling 3) is the handover [`Checkpoint`] verified by `Checkpoint::verify`
    /// with `checkpoint.db.same_database(db)` and `checkpoint.through <= E`.
    Hot {
        writer: KeyDigest,
        checkpoint: Option<Checkpoint>,
    },
    /// Park (`Hot -> Cold`: `through == E`, `chain == recovered_chain`,
    /// `leaves` empty; basis becomes `RootBasis::Checkpoint(Sealed)`), or
    /// cold re-root (`Cold -> Cold`: `leaves` non-empty folded onto previous
    /// checkpoint; basis becomes `RootBasis::Reroot`).
    Cold {
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        leaves: Vec<Digest32>,
        last_masking: Lsn,
    },
    /// Terminal. For declared loss (`lost: true`), `evidence` must cover a
    /// lost quorum; if fence reaches a quorum, refused `NotLost`. `durable`
    /// is the newest [`Checkpoint`] if any; if `None`, the loss resolves to
    /// the database's prior checkpoint or birth basis (`Empty` or `Fork`,
    /// Ruling 5) — declared loss is never refused for being unrooted.
    End {
        root: Option<Bytes>,
        successor: Option<(PoolId, DbId)>,
        lost: bool,
        evidence: Option<LossEvidence>,
        durable: Option<Checkpoint>,
    },
}

/// Termination evidence for a declared loss: the keepers the operator
/// declares destroyed, and an opaque record of why.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LossEvidence {
    pub keepers: Vec<KeeperId>,
    pub statement: Bytes,
}

impl LossEvidence {
    /// Whether the evidence names at least `MEMBERS - QUORUM + 1` distinct
    /// members of `members`.
    pub fn covers(&self, members: &[Member]) -> bool {
        let named: std::collections::BTreeSet<KeeperId> = self
            .keepers
            .iter()
            .copied()
            .filter(|k| members.iter().any(|m| m.keeper == *k))
            .collect();
        named.len() > MEMBERS - QUORUM
    }

    /// Whether the evidence names at least `MEMBERS - QUORUM + 1` distinct keepers.
    pub fn has_quorum_loss(&self) -> bool {
        let distinct: std::collections::BTreeSet<KeeperId> = self.keepers.iter().copied().collect();
        distinct.len() > MEMBERS - QUORUM
    }
}

/// One fresh-read query of a segment (`IDEAL.md` §0.3 item 1).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Query {
    pub fenced: bool,
    pub target: Lsn,
    pub commit: Lsn,
    pub last_masking: Lsn,
}

/// What a fresh reader does with one [`Query`] (one reader rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Answer {
    Serve { cut: Lsn },
    Apply { target: Lsn },
    Requery,
    Reread,
}

impl Query {
    /// True iff the quorum was all unfenced and `commit >= target`.
    pub fn committed(&self) -> bool {
        !self.fenced && self.commit >= self.target
    }

    /// The single fresh-read rule: answer only from an all-unfenced quorum
    /// response received after invocation showing `commit >= target`.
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

/// A page of committed, decrypted records of one segment, with the ciphertext
/// chain digest after the last record returned (or at `from - 1` if empty).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub records: Vec<(Lsn, Record)>,
    pub committed: Lsn,
    pub sealed: bool,
    /// Ciphertext chain digest at the end of `records` (or just before `from` if empty).
    pub chain: Digest32,
}

/// Keeper-witnessed wall time of one append (µs since the Unix epoch).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct TimeWitness {
    pub lo: i64,
    pub hi: i64,
    pub acks: Vec<(KeeperId, i64)>,
}

impl TimeWitness {
    pub fn of(acks: Vec<(KeeperId, i64)>) -> Self {
        let lo = acks.iter().map(|(_, t)| *t).min().unwrap_or(0);
        let hi = acks.iter().map(|(_, t)| *t).max().unwrap_or(0);
        Self { lo, hi, acks }
    }
}

/// One keeper's clock reading, signed under its CA-bound identity
/// (`SignKind::Witness`) for one cell and one caller nonce. It reads no
/// segment state and writes nothing.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SignedWitness {
    pub keeper: KeeperId,
    /// The zone this keeper's certificate names, as the keeper states it.
    pub zone: String,
    /// The keeper's wall clock when it answered, µs since the Unix epoch.
    pub at_us: i64,
    pub signature: identity::IdentitySignature,
}

impl SignedWitness {
    /// `cell (u16 length ‖ bytes) ‖ keeper u128 ‖ zone (u16 length ‖ bytes)
    /// ‖ at_us i64 ‖ nonce 32`.
    pub fn message(
        cell: &CellId,
        keeper: KeeperId,
        zone: &str,
        at_us: i64,
        nonce: &[u8; 32],
    ) -> Vec<u8> {
        fn put(out: &mut Vec<u8>, text: &str) {
            out.extend_from_slice(&u16::try_from(text.len()).unwrap_or(u16::MAX).to_be_bytes());
            out.extend_from_slice(text.as_bytes());
        }
        let mut out = Vec::with_capacity(2 + cell.as_str().len() + 16 + 2 + zone.len() + 8 + 32);
        put(&mut out, cell.as_str());
        out.extend_from_slice(&keeper.0.to_be_bytes());
        put(&mut out, zone);
        out.extend_from_slice(&at_us.to_be_bytes());
        out.extend_from_slice(nonce);
        out
    }

    pub fn sign(
        signer: &dyn IdentitySigner,
        cell: &CellId,
        zone: &str,
        at_us: i64,
        nonce: &[u8; 32],
    ) -> std::io::Result<Self> {
        let keeper = signer.keeper();
        let message = Self::message(cell, keeper, zone, at_us, nonce);
        Ok(Self {
            keeper,
            zone: zone.to_owned(),
            at_us,
            signature: signer.sign(SignKind::Witness, &message)?,
        })
    }

    /// Whether this is `keeper`'s signature over `(cell, keeper, zone, at_us,
    /// nonce)`, by an identity valid at `at_us`.
    pub fn verifies(&self, cell: &CellId, nonce: &[u8; 32], verifier: &dyn IdentityVerifier) -> bool {
        let message = Self::message(cell, self.keeper, &self.zone, self.at_us, nonce);
        let at_ms = u64::try_from(self.at_us.max(0) / 1000).unwrap_or(0);
        verifier.verify_identity(
            self.keeper,
            at_ms,
            SignKind::Witness,
            &message,
            &self.signature,
        )
    }
}

/// How far above the lower median of a witness's answers one may be and
/// still count toward its `lo`/`hi` ([`Witnessed::inliers`]), and how far a
/// keeper's wall clock may move past its last signed witness time before it
/// refuses to sign: ten minutes.
pub const MAX_WITNESS_STEP: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// What [`LogApi::witness`] returns: keeper-witnessed time (`lo = min`,
/// `hi = max` over the [`Witnessed::inliers`]) and every signed answer
/// behind it.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Witnessed {
    pub time: TimeWitness,
    pub answers: Vec<SignedWitness>,
}

impl Witnessed {
    /// The time of `answers`: `lo`/`hi` over their [`Witnessed::inliers`].
    /// Every answer stays in `answers`, dropped ones included.
    pub fn of(answers: Vec<SignedWitness>) -> Self {
        Self {
            time: TimeWitness::of(
                Self::inliers(&answers)
                    .iter()
                    .map(|a| (a.keeper, a.at_us))
                    .collect(),
            ),
            answers,
        }
    }

    /// The answers that count toward `lo` and `hi`: those at most
    /// [`MAX_WITNESS_STEP`] above the lower median of their times
    /// ([`rules::witness_inliers`]). A keeper stuck far in the future (its
    /// persisted last signed time ahead of every clock) is dropped while it
    /// is a minority; the least time is always kept, so `lo` never moves.
    pub fn inliers(answers: &[SignedWitness]) -> Vec<SignedWitness> {
        let times: Vec<i64> = answers.iter().map(|a| a.at_us).collect();
        let max_step = i64::try_from(MAX_WITNESS_STEP.as_micros()).unwrap_or(i64::MAX);
        match rules::witness_inliers(&times, max_step) {
            Some(inliers) => answers
                .iter()
                .zip(inliers.keep)
                .filter(|(_, keep)| *keep)
                .map(|(answer, _)| answer.clone())
                .collect(),
            None => Vec::new(),
        }
    }

    /// The number of distinct zones among `answers`.
    pub fn zones(answers: &[SignedWitness]) -> usize {
        answers
            .iter()
            .map(|a| a.zone.as_str())
            .collect::<std::collections::HashSet<_>>()
            .len()
    }

    /// A verifier's check: every answer is a distinct keeper's verified
    /// signature for `(cell, nonce)`, the [`Witnessed::inliers`] span at
    /// least [`QUORUM`] distinct zones, and `time` is theirs. Returns the
    /// time.
    pub fn check(
        &self,
        cell: &CellId,
        nonce: &[u8; 32],
        verifier: &dyn IdentityVerifier,
    ) -> LogResult<TimeWitness> {
        let keepers: std::collections::HashSet<KeeperId> =
            self.answers.iter().map(|a| a.keeper).collect();
        if keepers.len() != self.answers.len()
            || !self.answers.iter().all(|a| a.verifies(cell, nonce, verifier))
        {
            return Err(LogError::Corrupted);
        }
        let inliers = Self::inliers(&self.answers);
        if Self::zones(&inliers) < QUORUM {
            return Err(LogError::Unavailable);
        }
        let time = TimeWitness::of(inliers.iter().map(|a| (a.keeper, a.at_us)).collect());
        if time != self.time {
            return Err(LogError::Corrupted);
        }
        Ok(time)
    }
}

/// A committed append: its last position, the ciphertext chain digest at `end`,
/// and the keeper-witnessed time.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Appended {
    pub end: Lsn,
    /// Ciphertext chain digest of the segment at `end`.
    pub chain: Digest32,
    pub witnessed: TimeWitness,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum LogError {
    Fenced,
    NotWriter,
    NotSilent { remaining_ms: u64 },
    NotInScope,
    Gap { accepted: Lsn },
    Full,
    NotFound,
    Exists,
    FormatUnsupported,
    Moved { current: Box<Versioned<Head>> },
    Ended,
    TailBeyondRoot { end: Lsn },
    RootBeyondTail { end: Lsn },
    UnprovenLoss,
    NotLost,
    StaleRoot { through: Lsn },
    ChainMismatch { chain: Digest32 },
    InvalidFence,
    InvalidBasis,
    ForkParent,
    RootUnavailable,
    /// The requested position is below the segment's lowest retained position `base`.
    Trimmed { base: Lsn },
    NotFenced,
    Needed { through: Lsn },
    /// From `append`: nothing of this batch was appended; retry on a new
    /// segment at the same position. An append whose outcome is unknown
    /// (some member accepted without a quorum) is `Unavailable` instead.
    Expired,
    TooLarge { max: usize },
    /// The segment's data key `K_S` was deleted from the key home.
    Punctured,
    Busy,
    Unavailable,
    Corrupted,
}

impl fmt::Display for LogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogError::NotLost => formatter.write_str("not-lost: quorum reachable"),
            other => fmt::Debug::fmt(other, formatter),
        }
    }
}

impl std::error::Error for LogError {}

pub type LogResult<T> = std::result::Result<T, LogError>;

/// What a fresh read may answer from.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fresh {
    Hot {
        head: Versioned<Head>,
        segment: SegmentRef,
        query: Query,
    },
    Settled(Versioned<Head>),
}

/// The log interface (`Log` in Logkeeper, `MemoryLog` as the reference).
pub trait LogApi: Send + Sync {
    /// Sets the [`RootFetch`] hook used by [`Checkpoint::verify`].
    fn set_root_fetch(&self, roots: std::sync::Arc<dyn RootFetch>);

    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Option<Versioned<Head>>>>;

    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>>;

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

    fn seal<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>>;

    fn append<'a>(
        &'a self,
        segment: &'a SegmentRef,
        at: Lsn,
        records: Vec<Record>,
    ) -> BoxFuture<'a, LogResult<Appended>>;

    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<Query>>;

    fn predecessor<'a>(
        &'a self,
        segment: &'a SegmentRef,
    ) -> BoxFuture<'a, LogResult<Option<SegmentRef>>>;

    fn read<'a>(
        &'a self,
        segment: &'a SegmentRef,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, LogResult<Page>>;

    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<FenceCertificate>>;

    /// Reclaims a prefix of `segment` covered by a verified [`Checkpoint`]
    /// (`coverage.db == *segment.db()`, `Checkpoint::verify`), advancing the
    /// keepers' lowest retained position `base` up to `min(coverage.through, accepted) + 1`.
    fn trim<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, LogResult<()>>;

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Fresh>>;

    fn genesis<'a>(
        &'a self,
        segment: SegmentId,
        members: &'a [Member],
    ) -> BoxFuture<'a, LogResult<SegmentRef>>;

    /// Writer self-seal onto a fresh segment, optionally carrying a handover
    /// [`Checkpoint`] (Ruling 3).
    fn reseal<'a>(
        &'a self,
        db: &'a DbRef,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>>;

    /// True when the writer must self-seal: a member fenced, expired, or
    /// degraded, or the segment reached `D_seg` (`segment_lifetime`).
    fn needs_reseal(&self, segment: SegmentId) -> bool;

    /// Writer only: a [`Checkpoint`] for the durable root digest `root` and
    /// `last_masking` at `through`, which is either a committed batch end of
    /// `segment` (`Committed`, a fresh writer `BatchSeal`), or lies in a
    /// sealed predecessor `P` of `segment`'s own chain (at most 64 links):
    /// `through == E(P)` gives `Sealed` with the link's quorum fence
    /// certificate; a batch end below `E(P)` gives `Committed` with `P`'s
    /// writer seal (`commit = E(P)`) only if this writer wrote `P`, else
    /// `Needed { through: E(P) }`. `NotFound` outside the chain or off a
    /// batch end; `InvalidBasis` if `last_masking` is outside
    /// `[masking_base, through]` of the named segment (SPEC §3.3).
    fn checkpoint(
        &self,
        segment: &SegmentRef,
        through: Lsn,
        root: Digest32,
        last_masking: Lsn,
    ) -> LogResult<Checkpoint>;

    /// Writer only: the seal `checkpoint` would put in `Committed` evidence
    /// for the batch end `through` of `segment` (this writer's current
    /// segment): signed by `segment`'s writer key (`SignKind::Batch`),
    /// `last = through`, the chain at `through`, `commit >= through`.
    /// `NotFound` if `through` is not a batch end of `segment`,
    /// `Unavailable` until it is committed, `NotWriter` if this is not
    /// `segment`'s writer. A caller keeps it with a pending cut, so that any
    /// later writer can build the checkpoint with
    /// [`Checkpoint::committed_from`] even after this writer is gone.
    fn committed_seal(&self, segment: &SegmentRef, through: Lsn) -> LogResult<BatchSeal>;

    /// Deletes `K_S` from the key home, then asks keepers to drop `segment`'s
    /// bytes. Refuses unless `segment` is fenced, not needed by the head, and
    /// `coverage` passes [`Checkpoint::verify`] for `segment.db()` with
    /// `coverage.through >= E(S)` (`IDEAL.md` §0.1, §0.2).
    fn drop_segment<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, LogResult<()>>;

    /// Keeper-witnessed wall time for `scope.cell`, with no write and no
    /// segment: one round to the cell's keepers, each answering its clock
    /// signed over `(cell, keeper, zone, at_us, nonce)` (`SignKind::Witness`).
    /// Needs verified answers from [`QUORUM`] distinct zones, else
    /// `Unavailable`; a scope of another cell than the caller's is
    /// `NotInScope`. Any pool of the cell may ask (`control` included).
    fn witness<'a>(
        &'a self,
        scope: &'a Scope,
        nonce: [u8; 32],
    ) -> BoxFuture<'a, LogResult<Witnessed>>;

    fn feed<'a>(&'a self, db: &'a DbRef, from: Lsn, max: usize) -> BoxFuture<'a, LogResult<Feed>> {
        Box::pin(feed_via(self, db, from, max))
    }
}

/// One step of a change feed.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Feed {
    Records {
        records: Vec<(Lsn, Record)>,
        committed: Lsn,
    },
    History {
        /// Records at or below `through` live in immutable history.
        through: Lsn,
    },
}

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
                Feed::History { through }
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
                    through: segment.genesis.predecessor_end(),
                });
            }
        }
    }
    match log.read(&segment, from, max).await {
        Ok(page) => Ok(Feed::Records {
            records: page.records,
            committed: page.committed,
        }),
        Err(LogError::Trimmed { base }) => Ok(Feed::History {
            through: Lsn(base.0.saturating_sub(1)),
        }),
        Err(LogError::Punctured) => Ok(Feed::History {
            through: segment.genesis.predecessor_end(),
        }),
        Err(error) => Err(error),
    }
}

/// Pure drop rule (`IDEAL.md` §0.1): segment `S`, ended at `end` (`E(S)`),
/// may be dropped only with a checkpoint whose `through >= end`.
pub fn drop_admitted(coverage: &Checkpoint, end: Lsn) -> bool {
    rules::drop_covers(coverage.through.0, end.0)
}

/// Whole drop check before deleting `K_S`: `coverage` is of `segment.db()`,
/// [`drop_admitted`], and [`Checkpoint::verify`] succeeds. Returns
/// `Err(LogError::Needed { through: end })` when `coverage.through < end`.
pub fn check_drop(
    segment: &SegmentRef,
    end: Lsn,
    coverage: &Checkpoint,
    verifier: &dyn IdentityVerifier,
    fetch: &dyn RootFetch,
) -> LogResult<()> {
    if coverage.db != *segment.db() {
        return Err(LogError::InvalidBasis);
    }
    if !drop_admitted(coverage, end) {
        return Err(LogError::Needed { through: end });
    }
    coverage
        .verify(verifier, fetch)
        .map(|_| ())
        .map_err(Into::into)
}

/// The full async drop guard (`IDEAL.md` §0.1, §0.2) used by [`LogApi::drop_segment`]:
/// confirms `segment` is fenced and not the active head, determines `E(S)`,
/// and runs [`check_drop`].
pub async fn admit_drop<L: LogApi + ?Sized>(
    log: &L,
    segment: &SegmentRef,
    coverage: &Checkpoint,
    verifier: &dyn IdentityVerifier,
    fetch: &dyn RootFetch,
) -> LogResult<()> {
    let db = segment.db();
    if coverage.db != *db {
        return Err(LogError::InvalidBasis);
    }
    coverage.verify(verifier, fetch)?;
    let head = log.head(db).await?.ok_or(LogError::NotFound)?;
    let mut recorded_end = None;
    if let Head::Hot { genesis, .. } = &head.value {
        let mut current = SegmentRef::new(genesis.clone());
        loop {
            if current.id == segment.id {
                return Err(LogError::Needed {
                    through: coverage.through,
                });
            }
            match &current.genesis.predecessor {
                Predecessor::Empty | Predecessor::Checkpoint(_) | Predecessor::Root { .. } => {
                    break;
                }
                Predecessor::Segment { id, end, .. } if *id == segment.id => {
                    recorded_end = Some(*end);
                    break;
                }
                Predecessor::Segment { .. } => match log.predecessor(&current).await {
                    Ok(Some(older)) => current = older,
                    Ok(None) | Err(LogError::NotFound) => break,
                    Err(e) => return Err(e),
                },
            }
        }
    }
    let query = log.query(segment).await?;
    if !query.fenced {
        return Err(LogError::NotFenced);
    }
    let sealed_through = matches!(
        &coverage.evidence,
        CheckpointEvidence::Sealed { genesis, .. } if genesis.id() == segment.id
    )
    .then_some(coverage.through.0);
    let end = Lsn(rules::drop_end(
        recorded_end.map(|e: Lsn| e.0),
        sealed_through,
        query.target.0,
    ));
    if !drop_admitted(coverage, end) {
        return Err(LogError::Needed { through: end });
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

    struct MapRoots(std::collections::HashMap<(DbRef, [u8; 32]), FetchedRoot>);

    impl RootFetch for MapRoots {
        fn fetch_root(&self, db: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
            self.0.get(&(db.clone(), *digest)).cloned()
        }
    }

    fn db() -> DbRef {
        DbRef {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
            db: DbId(7),
        }
    }

    fn genesis() -> SegmentGenesis {
        SegmentGenesis {
            format: LOG_FORMAT,
            db: db(),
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
    fn genesis_round_trips_and_header_id_matches() {
        let g = genesis();
        assert!(g.well_formed());
        assert_eq!(SegmentGenesis::decode(&g.bytes()), Some(g.clone()));
        assert_eq!(g.id(), g.header().id());
        let mut other = g.clone();
        other.nonce = 43;
        assert_ne!(g.id(), other.id());
        // L8: unknown/old format numbers are refused by shape checks.
        for bad_format in [LOG_FORMAT - 1, LOG_FORMAT + 1, 0] {
            let mut bad = g.clone();
            bad.format = bad_format;
            assert!(!bad.header().well_formed(), "header format {bad_format}");
            assert!(!bad.well_formed(), "genesis format {bad_format}");
        }
        assert!(SegmentRef::new(g).consistent());
    }

    #[test]
    fn changing_any_genesis_field_changes_the_id() {
        let g = genesis();
        let id = g.id();
        type Change = fn(&mut SegmentGenesis);
        let changes: [(&str, Change); 13] = [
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
            ("members", |g| g.members[0].keeper = KeeperId(9)),
            ("member zone", |g| g.members[0].zone = "z".to_owned()),
            ("masking_base", |g| g.masking_base = Lsn(4)),
            ("nonce", |g| g.nonce += 1),
        ];
        for (field, change) in changes {
            let mut other = g.clone();
            change(&mut other);
            assert_ne!(other, g, "{field}");
            assert_ne!(other.id(), id, "{field}");
        }
    }

    #[test]
    fn checkpoint_verify_checks_signature_db_and_fetched_root() {
        let writer = Signer::from_seed(&[42; 32]);
        let mut g = genesis();
        g.segment_key = writer.public_key();
        let seg = SegmentRef::new(g);
        let chain = chain_fold_leaves(chain_base(seg.id), &[[1; 32], [2; 32]]);
        let root_bytes = Bytes::from_static(b"root@12");
        let root_dig = root_digest(&root_bytes);
        // Ordinary BatchSeal (`SignKind::Batch`) at `through` is valid Committed evidence.
        let seal = BatchSeal::sign_batch(&writer, seg.id, Lsn(12), chain, Lsn(12));
        let cp = Checkpoint::committed(&seg, Lsn(12), chain, root_dig, Lsn(11), seal);

        let mut roots = MapRoots(Default::default());
        assert_eq!(cp.verify(ids(), &roots), Err(CheckpointError::RootUnavailable));

        roots.0.insert(
            (db(), root_dig),
            FetchedRoot {
                bytes: root_bytes.clone(),
                db: db(),
                through: Lsn(12),
                chain,
                basis: RootBasis::Checkpoint(Box::new(cp.clone())),
            },
        );
        assert!(cp.verify(ids(), &roots).is_ok());
        assert_eq!(check_drop(&seg, Lsn(12), &cp, ids(), &roots), Ok(()));
        assert_eq!(
            check_drop(&seg, Lsn(13), &cp, ids(), &roots),
            Err(LogError::Needed { through: Lsn(13) })
        );
        assert_eq!(
            check_drop(&seg, Lsn(12), &cp, ids(), &NoRoots),
            Err(LogError::RootUnavailable)
        );
        assert_eq!(
            RootBasis::Checkpoint(Box::new(cp.clone())).check(
                &db(),
                Lsn(12),
                &chain,
                Lsn(11),
                Some(&root_bytes),
                ids(),
                Some(&NoRoots)
            ),
            Err(LogError::RootUnavailable)
        );

        // A SignKind::Checkpoint signature is refused on Committed BatchSeal evidence.
        let payload = BatchSeal::payload(seg.id, Lsn(12), &chain, Lsn(12));
        let wrong_kind_seal = BatchSeal {
            last: Lsn(12),
            chain,
            commit: Lsn(12),
            signature: Signature(writer.sign(SignKind::Checkpoint, &payload)),
        };
        let bad_kind =
            Checkpoint::committed(&seg, Lsn(12), chain, root_dig, Lsn(11), wrong_kind_seal);
        assert_eq!(
            bad_kind.verify(ids(), &roots),
            Err(CheckpointError::BadSignature)
        );

        // Wrong db is refused.
        let mut wrong_db = cp.clone();
        wrong_db.db.db = DbId(99);
        assert_eq!(wrong_db.verify(ids(), &roots), Err(CheckpointError::WrongDb));

        // Committed evidence refusals: BelowBase (Malformed), SealMismatch, Uncommitted.
        let below_seal = BatchSeal::sign_batch(&writer, seg.id, Lsn(10), chain, Lsn(10));
        let below = Checkpoint::committed(&seg, Lsn(10), chain, root_dig, Lsn(10), below_seal);
        assert_eq!(below.verify_evidence(ids()), Err(CheckpointError::Malformed));

        let wrong_last_seal = BatchSeal::sign_batch(&writer, seg.id, Lsn(13), chain, Lsn(13));
        let wrong_last =
            Checkpoint::committed(&seg, Lsn(12), chain, root_dig, Lsn(11), wrong_last_seal);
        assert_eq!(
            wrong_last.verify_evidence(ids()),
            Err(CheckpointError::SealMismatch)
        );

        let mut wrong_chain = chain;
        wrong_chain[0] ^= 1;
        let wrong_chain_seal =
            BatchSeal::sign_batch(&writer, seg.id, Lsn(12), wrong_chain, Lsn(12));
        let bad_chain =
            Checkpoint::committed(&seg, Lsn(12), chain, root_dig, Lsn(11), wrong_chain_seal);
        assert_eq!(
            bad_chain.verify_evidence(ids()),
            Err(CheckpointError::SealMismatch)
        );

        let uncommitted_seal = BatchSeal::sign_batch(&writer, seg.id, Lsn(12), chain, Lsn(11));
        let uncommitted =
            Checkpoint::committed(&seg, Lsn(12), chain, root_dig, Lsn(11), uncommitted_seal);
        assert_eq!(
            uncommitted.verify_evidence(ids()),
            Err(CheckpointError::Uncommitted)
        );

        // RootMismatch refusals from `Checkpoint::verify`: digest, through, chain, db.
        let mut bad_root_bytes = MapRoots(Default::default());
        bad_root_bytes.0.insert(
            (db(), root_dig),
            FetchedRoot {
                bytes: Bytes::from_static(b"wrong-root-bytes"),
                db: db(),
                through: Lsn(12),
                chain,
                basis: RootBasis::Checkpoint(Box::new(cp.clone())),
            },
        );
        assert_eq!(
            cp.verify(ids(), &bad_root_bytes),
            Err(CheckpointError::RootMismatch)
        );

        let mut bad_root_through = MapRoots(Default::default());
        bad_root_through.0.insert(
            (db(), root_dig),
            FetchedRoot {
                bytes: root_bytes.clone(),
                db: db(),
                through: Lsn(11),
                chain,
                basis: RootBasis::Checkpoint(Box::new(cp.clone())),
            },
        );
        assert_eq!(
            cp.verify(ids(), &bad_root_through),
            Err(CheckpointError::RootMismatch)
        );

        let mut bad_root_chain = MapRoots(Default::default());
        bad_root_chain.0.insert(
            (db(), root_dig),
            FetchedRoot {
                bytes: root_bytes.clone(),
                db: db(),
                through: Lsn(12),
                chain: wrong_chain,
                basis: RootBasis::Checkpoint(Box::new(cp.clone())),
            },
        );
        assert_eq!(
            cp.verify(ids(), &bad_root_chain),
            Err(CheckpointError::RootMismatch)
        );

        let mut bad_root_db = MapRoots(Default::default());
        let mut other_db = db();
        other_db.db = DbId(88);
        bad_root_db.0.insert(
            (db(), root_dig),
            FetchedRoot {
                bytes: root_bytes.clone(),
                db: other_db,
                through: Lsn(12),
                chain,
                basis: RootBasis::Checkpoint(Box::new(cp.clone())),
            },
        );
        assert_eq!(
            cp.verify(ids(), &bad_root_db),
            Err(CheckpointError::RootMismatch)
        );

        // Sealed checkpoint verifies only when max accepted E == through exactly.
        let cert = certificate(seg.id, &[(4, 12, chain), (5, 11, [9; 32])]);
        let sealed_cp = Checkpoint::sealed(&seg, Lsn(12), chain, root_dig, Lsn(11), cert.clone());
        assert!(sealed_cp.verify(ids(), &roots).is_ok());
        assert_eq!(Checkpoint::decode(&sealed_cp.bytes()), Some(sealed_cp));
        // through < E (11 < 12) is refused.
        let too_low = Checkpoint::sealed(&seg, Lsn(11), [9; 32], root_dig, Lsn(11), cert.clone());
        assert_eq!(too_low.verify_evidence(ids()), Err(CheckpointError::BadQuorum));
        // through > E (13 > 12) is refused.
        let too_high = Checkpoint::sealed(&seg, Lsn(13), chain, root_dig, Lsn(11), cert);
        assert_eq!(too_high.verify_evidence(ids()), Err(CheckpointError::BadQuorum));
    }

    #[test]
    fn head_records_and_five_root_bases_round_trip() {
        let writer = Signer::from_seed(&[42; 32]);
        let mut g = genesis();
        g.segment_key = writer.public_key();
        let seg = SegmentRef::new(g.clone());
        let chain = chain_fold_leaves(chain_base(seg.id), &[[1; 32]]);
        let cp = Checkpoint::committed(
            &seg,
            Lsn(11),
            chain,
            root_digest(b"r"),
            Lsn(5),
            BatchSeal::sign_batch(&writer, seg.id, Lsn(11), chain, Lsn(11)),
        );
        for head in [
            Head::hot(g.clone()),
            Head::Cold {
                root: Bytes::from_static(b"empty"),
                through: Lsn(0),
                chain: EMPTY_CHAIN,
                basis: RootBasis::Empty,
                last_masking: Lsn(0),
            },
            Head::Cold {
                root: Bytes::from_static(b"r"),
                through: Lsn(11),
                chain,
                basis: RootBasis::Checkpoint(Box::new(cp.clone())),
                last_masking: Lsn(5),
            },
            Head::Cold {
                root: Bytes::from_static(b"fork"),
                through: Lsn(7),
                chain: fork_chain(&cp, Lsn(7)),
                basis: RootBasis::Fork {
                    parent: Box::new(cp.clone()),
                    cap: Lsn(7),
                },
                last_masking: Lsn(5),
            },
            Head::Cold {
                root: Bytes::from_static(b"reroot"),
                through: Lsn(12),
                chain: chain_fold_leaves(chain, &[[9; 32]]),
                basis: RootBasis::Reroot {
                    prev: Box::new(cp.clone()),
                    leaves: vec![[9; 32]],
                },
                last_masking: Lsn(12),
            },
            Head::End {
                end: Lsn(11),
                root: Some(Bytes::from_static(b"r")),
                chain,
                basis: RootBasis::Lost {
                    durable: DurablePoint::Checkpoint(Box::new(cp)),
                    evidence: LossEvidence {
                        keepers: vec![KeeperId(5), KeeperId(6)],
                        statement: Bytes::from_static(b"ticket"),
                    },
                },
                successor: Some((PoolId::new("q").unwrap(), DbId(3))),
                lost: true,
                last_masking: Lsn(5),
            },
        ] {
            let record = HeadRecord {
                db: g.db.clone(),
                version: HeadVersion(5),
                nonce: 77,
                head,
            };
            let encoded = record.bytes();
            assert_eq!(HeadRecord::decode(&encoded), Some(record.clone()));
            // L8: old HEAD_TAG and unknown LOG_FORMAT are refused.
            let mut old_tag = b"logkeeper/head/v12\0".to_vec();
            old_tag.extend_from_slice(&encoded[HEAD_TAG.len()..]);
            assert_eq!(HeadRecord::decode(&old_tag), None);
            for bad_fmt in [LOG_FORMAT - 1, LOG_FORMAT + 1] {
                let mut bad = encoded.clone();
                bad[HEAD_TAG.len()..HEAD_TAG.len() + 2].copy_from_slice(&bad_fmt.to_be_bytes());
                assert_eq!(HeadRecord::decode(&bad), None, "head format {bad_fmt}");
            }
        }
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
