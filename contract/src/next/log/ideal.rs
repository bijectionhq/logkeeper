//! The `IDEAL.md` §0 target interface, staged beside the current contract.
//!
//! **Staging module.** This is the interface the §0 hard cutover lands:
//! one key per segment (§0.1), one checkpoint (§0.2), one reader rule, one
//! signing operation (§0.3). It is additive: nothing in the crate uses it
//! yet. The cutover moves these types into [`super`] and deletes the old
//! ones (`DurableRoot`, `FlushBasis`, `ForkFrom`, `RootPrev`, the old
//! `Checkpoint`, `RootBasis`, `Predecessor`, `SegmentGenesis`, epoch keys);
//! until then a consumer (RTDB) codes against `journal_contract::next::log::ideal`.
//!
//! It reuses the current contract's types where §0 keeps them:
//! [`DbRef`], [`Lsn`], [`Digest32`], [`Member`], [`BatchSeal`],
//! [`FenceCertificate`], [`super::SignedFenced`], [`IdentitySignature`],
//! [`LossEvidence`], [`Query`] and the chain functions. The current batch
//! seal (`"logkeeper/batch/v1\0" ‖ payload`) and fence reply
//! (`FENCED_CONTEXT`) signatures are already the §0 [`SignKind::Batch`] and
//! [`SignKind::Fenced`] signatures; [`SignKind::Checkpoint`] is new.
//!
//! - [`SegmentHeader`]: the constant-size commitment to a genesis
//!   (`predecessor` replaced by `predecessor_digest`). A segment's id is the
//!   first 16 bytes of `SHA-256(SEGMENT_TAG ‖ header bytes)`, so
//!   `genesis.id() == genesis.header().id()`.
//! - [`Checkpoint`]: "history of `db` through `through` with chain `chain`
//!   is durable in the root object digesting to `root`", proved by
//!   [`CheckpointEvidence::Committed`] (the writer's checkpoint seal) or
//!   [`CheckpointEvidence::Sealed`] (a quorum fence certificate whose
//!   `E == through`). [`Checkpoint::verify`] is the one check.
//! - [`RootBasis`]: `Empty`, `Checkpoint`, `Fork`, `Reroot`, `Lost`.
//! - [`SegmentKeys`]: `K_S` at `keys/<domain>/seg/<segment>`;
//!   [`seal_record_payload`] / [`open_record_payload`] seal record
//!   payloads under it; [`ciphertext_leaf`] is the leaf.
//! - [`SignKind`]: the closed set of signature kinds and their contexts.
//! - [`IdealLogApi`]: the `LogApi` with §0's bases, `drop_segment` and the
//!   `D_seg` roll. [`drop_admitted`] is the drop rule as a pure function.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::sync::Mutex;
use std::time::Duration;

use bytes::Bytes;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use super::{
    Appended, BatchSeal, BoxFuture, Cursor, DbId, DbRef, Digest32, EMPTY_CHAIN, FenceCertificate,
    HeadVersion, IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId, KeyDigest,
    LogError, LogResult, LossEvidence, Lsn, MEMBERS, Member, NodeId, Page, PoolId, QUORUM, Query,
    Record, SegmentId, Signature, Signer, Versioned, chain_fold_leaves, put_db,
};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// The format of §0 geneses and head values.
pub const LOG_FORMAT: u16 = 13;

/// The segment id tag: `id = SHA-256(SEGMENT_TAG ‖ header bytes)[..16]`.
pub const SEGMENT_TAG: &[u8] = b"logkeeper/segment/v17\0";

/// The tag of a fork child's chain seed ([`fork_chain`]).
pub const FORK_CHAIN_TAG: &[u8] = b"logkeeper/fork-chain/v1\0";

/// The tag that starts a sealed record payload's AAD ([`payload_aad`]).
pub const PAYLOAD_TAG: &[u8] = b"logkeeper/payload/v1\0";

/// `D_seg`: a writer self-seals onto a new segment at least this often, so
/// no `K_S` outlives a day of writes (§0.1).
pub const D_SEG: Duration = Duration::from_secs(24 * 3600);

/// `L_key`: the longest a reader caches a segment key before re-reading the
/// key home (§0.1).
pub const L_KEY: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// One signing operation (§0.3 item 2)
// ---------------------------------------------------------------------------

/// Every signature kind in Logkeeper. Each maps to one context string
/// `"logkeeper/<kind>/v1\0"`; a signature of one kind never verifies as
/// another.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SignKind {
    /// A batch or beacon seal ([`BatchSeal`]), by the segment writer key.
    Batch,
    /// A checkpoint seal ([`CheckpointEvidence::Committed`]), by the segment
    /// writer key.
    Checkpoint,
    /// A keeper's fence reply ([`super::SignedFenced`]), by its CA identity key.
    Fenced,
    /// A node attestation, by the node's CA identity key.
    Attestation,
}

/// The key a [`SignKind`] is signed with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SignKey {
    /// The segment writer key (`SegmentHeader::segment_key`, Ed25519).
    SegmentWriter,
    /// The node's CA identity key (its mTLS certificate's key).
    Identity,
}

impl SignKind {
    /// Every kind.
    pub const ALL: [SignKind; 4] = [
        SignKind::Batch,
        SignKind::Checkpoint,
        SignKind::Fenced,
        SignKind::Attestation,
    ];

    /// The context prefix `"logkeeper/<kind>/v1\0"`.
    pub const fn context(self) -> &'static [u8] {
        match self {
            Self::Batch => b"logkeeper/batch/v1\0",
            Self::Checkpoint => b"logkeeper/checkpoint/v1\0",
            Self::Fenced => b"logkeeper/fenced/v1\0",
            Self::Attestation => b"logkeeper/attestation/v1\0",
        }
    }

    /// Which key signs this kind.
    pub const fn key(self) -> SignKey {
        match self {
            Self::Batch | Self::Checkpoint => SignKey::SegmentWriter,
            Self::Fenced | Self::Attestation => SignKey::Identity,
        }
    }
}

/// `kind.context() ‖ bytes`: exactly what is signed and verified.
pub fn signed_bytes(kind: SignKind, bytes: &[u8]) -> Vec<u8> {
    let context = kind.context();
    let mut out = Vec::with_capacity(context.len() + bytes.len());
    out.extend_from_slice(context);
    out.extend_from_slice(bytes);
    out
}

/// The segment writer key's signature of `(kind, bytes)`. `kind` must be a
/// [`SignKey::SegmentWriter`] kind; [`verify`] refuses any other.
pub fn sign(signer: &Signer, kind: SignKind, bytes: &[u8]) -> [u8; 64] {
    debug_assert_eq!(kind.key(), SignKey::SegmentWriter);
    signer.sign(&signed_bytes(kind, bytes))
}

/// Whether `signature` is `key`'s signature of `(kind, bytes)`. False for
/// a kind the segment writer key does not sign.
pub fn verify(key: &[u8; 32], kind: SignKind, bytes: &[u8], signature: &[u8; 64]) -> bool {
    kind.key() == SignKey::SegmentWriter
        && super::verify_signature(key, &signed_bytes(kind, bytes), signature)
}

/// The CA identity key's signature of `(kind, bytes)`. Refuses a kind the
/// identity key does not sign.
pub fn sign_identity(
    signer: &dyn IdentitySigner,
    kind: SignKind,
    bytes: &[u8],
) -> io::Result<IdentitySignature> {
    if kind.key() != SignKey::Identity {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the identity key signs only fence replies and attestations",
        ));
    }
    signer.sign_identity(kind.context(), bytes)
}

/// Whether `signature` is keeper `keeper`'s identity signature of
/// `(kind, bytes)`, judged at `at_ms`. False for a writer kind.
pub fn verify_identity(
    verifier: &dyn IdentityVerifier,
    keeper: KeeperId,
    at_ms: u64,
    kind: SignKind,
    bytes: &[u8],
    signature: &IdentitySignature,
) -> bool {
    kind.key() == SignKey::Identity
        && verifier.verify_identity(keeper, at_ms, kind.context(), bytes, signature)
}

/// A batch or checkpoint seal's payload (no context):
/// `segment u128 ‖ last u64 ‖ chain 32 ‖ commit u64`.
pub fn batch_payload(segment: SegmentId, last: Lsn, chain: &Digest32, commit: Lsn) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + 8 + 32 + 8);
    out.extend_from_slice(&segment.0.to_be_bytes());
    out.extend_from_slice(&last.0.to_be_bytes());
    out.extend_from_slice(chain);
    out.extend_from_slice(&commit.0.to_be_bytes());
    out
}

fn sign_seal(
    signer: &Signer,
    kind: SignKind,
    segment: SegmentId,
    last: Lsn,
    chain: Digest32,
    commit: Lsn,
) -> BatchSeal {
    let payload = batch_payload(segment, last, &chain, commit);
    BatchSeal {
        last,
        chain,
        commit,
        signature: Signature(sign(signer, kind, &payload)),
    }
}

/// A batch or beacon seal ([`SignKind::Batch`]).
pub fn sign_batch(
    signer: &Signer,
    segment: SegmentId,
    last: Lsn,
    chain: Digest32,
    commit: Lsn,
) -> BatchSeal {
    sign_seal(signer, SignKind::Batch, segment, last, chain, commit)
}

/// A checkpoint seal ([`SignKind::Checkpoint`]): the writer's statement
/// that `last` is committed (`commit >= last`) with chain `chain`.
pub fn sign_checkpoint(
    signer: &Signer,
    segment: SegmentId,
    last: Lsn,
    chain: Digest32,
    commit: Lsn,
) -> BatchSeal {
    sign_seal(signer, SignKind::Checkpoint, segment, last, chain, commit)
}

fn seal_verifies(seal: &BatchSeal, kind: SignKind, header: &SegmentHeader) -> bool {
    let payload = batch_payload(header.id(), seal.last, &seal.chain, seal.commit);
    verify(&header.segment_key, kind, &payload, &seal.signature.0)
}

/// Whether `seal` is a batch seal of `header`'s segment under its writer key.
pub fn verifies_batch(seal: &BatchSeal, header: &SegmentHeader) -> bool {
    seal_verifies(seal, SignKind::Batch, header)
}

/// Whether `seal` is a checkpoint seal of `header`'s segment under its
/// writer key.
pub fn verifies_checkpoint(seal: &BatchSeal, header: &SegmentHeader) -> bool {
    seal_verifies(seal, SignKind::Checkpoint, header)
}

// ---------------------------------------------------------------------------
// Encoding helpers
// ---------------------------------------------------------------------------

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

fn exact<T>(bytes: &[u8], read: impl FnOnce(&mut Cursor<'_>) -> Option<T>) -> Option<T> {
    let mut input = Cursor(bytes);
    let value = read(&mut input)?;
    input.0.is_empty().then_some(value)
}

// ---------------------------------------------------------------------------
// Segment header and genesis (§0.2, AGY-QUESTIONS Q1)
// ---------------------------------------------------------------------------

/// Constant-size commitment to a segment's genesis: every field of
/// [`SegmentGenesis`] with `predecessor` replaced by its digest. Carried
/// in [`CheckpointEvidence`], so a checkpoint stays O(1) over any number of
/// parks, wakes and `D_seg` rolls.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SegmentHeader {
    pub format: u16,
    pub db: DbRef,
    pub writer: KeyDigest,
    pub writer_node: NodeId,
    /// The segment writer key (Ed25519 public key): signs
    /// [`SignKind::Batch`] and [`SignKind::Checkpoint`].
    pub segment_key: [u8; 32],
    pub base: Lsn,
    /// `SHA-256` of the canonical [`Predecessor`] bytes.
    pub predecessor_digest: Digest32,
    pub members: Vec<Member>,
    pub masking_base: Lsn,
    pub nonce: u128,
}

impl SegmentHeader {
    /// Canonical bytes: format u16, db, writer 32, writer_node u128,
    /// segment_key 32, base u64, predecessor_digest 32, members,
    /// masking_base u64, nonce u128.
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
        exact(bytes, Self::read)
    }

    /// The segment id: the first 16 bytes of
    /// `SHA-256(SEGMENT_TAG ‖ self.bytes())`, big-endian.
    pub fn id(&self) -> SegmentId {
        let mut hasher = Sha256::new();
        hasher.update(SEGMENT_TAG);
        hasher.update(self.bytes());
        let digest = hasher.finalize();
        let mut id = [0; 16];
        id.copy_from_slice(&digest[..16]);
        SegmentId(u128::from_be_bytes(id))
    }

    /// Shape: format [`LOG_FORMAT`], `1 <= base < u64::MAX`, three
    /// distinct keepers in three distinct non-empty zones, `masking_base < base`.
    pub fn well_formed(&self) -> bool {
        let members = self.members.len() == MEMBERS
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
            && members
            && self.masking_base < self.base
    }

    /// `base − 1`: the end a fence finds on an empty segment.
    pub fn floor(&self) -> Lsn {
        Lsn(self.base.0.saturating_sub(1))
    }

    pub fn is_member(&self, keeper: KeeperId) -> bool {
        self.members.iter().any(|m| m.keeper == keeper)
    }
}

/// What a §0 segment continues.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Predecessor {
    /// The first segment of a database woken from `Cold{Empty}`.
    Empty,
    /// Waking a parked head whose basis is a [`Checkpoint`].
    Checkpoint(Box<Checkpoint>),
    /// Waking a `Cold` head whose basis is `Fork`, `Reroot` or `Lost`.
    Root {
        digest: Digest32,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
    },
    /// Continuing a sealed segment (`base = end + 1`). `checkpoint` is the
    /// optional handover checkpoint from `Next::Hot`.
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
    /// Canonical bytes: u8 tag (0 Empty, 1 Checkpoint, 2 Root, 3 Segment),
    /// then the variant's fields in declaration order; options as u8 0/1.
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

    /// `SHA-256(self.bytes())`: [`SegmentHeader::predecessor_digest`].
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

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        exact(bytes, Self::read)
    }
}

/// A §0 segment's genesis.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SegmentGenesis {
    pub format: u16,
    /// The database; its cell and pool are the segment's scope.
    pub db: DbRef,
    /// The only key whose `append` keepers admit.
    pub writer: KeyDigest,
    /// The writer's node: a redirect hint.
    pub writer_node: NodeId,
    /// The segment writer key, fresh per segment.
    pub segment_key: [u8; 32],
    /// The segment's first position (`>= 1`).
    pub base: Lsn,
    pub predecessor: Predecessor,
    /// Exactly three, in three distinct zones.
    pub members: Vec<Member>,
    /// `last_masking` of the history at `base − 1`.
    pub masking_base: Lsn,
    /// Distinguishes two sealers' geneses of the same continuation.
    pub nonce: u128,
}

impl SegmentGenesis {
    /// The header: every field, `predecessor` as its digest.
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

    /// Canonical bytes: the header's layout with the predecessor's bytes in
    /// place of its digest.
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

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        exact(bytes, Self::read)
    }

    /// The segment id: `self.header().id()`.
    pub fn id(&self) -> SegmentId {
        self.header().id()
    }

    /// Shape: the header is well formed and the predecessor ends at `base − 1`.
    pub fn well_formed(&self) -> bool {
        let continues = match &self.predecessor {
            Predecessor::Empty => self.base == Lsn(1),
            Predecessor::Checkpoint(cp) => {
                cp.db == self.db && cp.through.0.checked_add(1) == Some(self.base.0)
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
                    .is_none_or(|c| c.db == self.db && c.through <= *end)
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

    pub fn floor(&self) -> Lsn {
        Lsn(self.base.0.saturating_sub(1))
    }

    pub fn is_member(&self, keeper: KeeperId) -> bool {
        self.members.iter().any(|m| m.keeper == keeper)
    }
}

/// A §0 segment named by its genesis. The id is derived, never trusted.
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

    /// Whether `id` is the genesis's id.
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

// ---------------------------------------------------------------------------
// Checkpoint (§0.2)
// ---------------------------------------------------------------------------

/// The one proof that history of `db` through `through` (chain `chain`,
/// `last_masking`) is durable in the root object digesting to `root`.
///
/// Used for a parked or ended head's root, a declared loss's durable point,
/// a fork's source, a genesis predecessor, a handover checkpoint, a
/// re-root's previous root and a drop's coverage.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Checkpoint {
    pub db: DbRef,
    pub through: Lsn,
    pub chain: Digest32,
    /// [`root_digest`] of the root object's bytes.
    pub root: Digest32,
    /// The history's `last_masking` at `through`.
    pub last_masking: Lsn,
    pub evidence: CheckpointEvidence,
}

/// What proves a [`Checkpoint`].
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CheckpointEvidence {
    /// The segment writer's checkpoint seal ([`SignKind::Checkpoint`]) at
    /// exactly `through` with `commit >= through`: a flush point of a hot
    /// segment.
    Committed {
        genesis: SegmentHeader,
        batch_seal: BatchSeal,
    },
    /// A quorum fence certificate of the segment whose `E == through` and
    /// whose chain there is `chain`: a sealed (parked or ended) segment.
    Sealed {
        genesis: SegmentHeader,
        fence_certificate: FenceCertificate,
    },
}

/// Why [`Checkpoint::verify`] refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckpointError {
    /// The header is not well formed, or `last_masking` is outside
    /// `[masking_base, through]`, or `through < base` for a committed one.
    Malformed,
    /// `genesis.db != db`.
    WrongDb,
    /// The checkpoint seal does not verify under `genesis.segment_key`
    /// with [`SignKind::Checkpoint`].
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
    /// A `Sealed` checkpoint of a fenced segment at its end `through`.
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

    /// A `Committed` checkpoint from the writer's checkpoint seal.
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

    /// The segment header the evidence names.
    pub fn genesis(&self) -> &SegmentHeader {
        match &self.evidence {
            CheckpointEvidence::Committed { genesis, .. }
            | CheckpointEvidence::Sealed { genesis, .. } => genesis,
        }
    }

    /// Whether root object bytes `root` digest to `self.root`.
    pub fn names(&self, root: &[u8]) -> bool {
        root_digest(root) == self.root
    }

    /// The evidence check alone (no root fetch), as a keeper runs it at
    /// genesis and as the first step of [`Self::verify`]:
    /// - the header is well formed, `genesis.db == db`,
    ///   `masking_base <= last_masking <= through`;
    /// - `Committed`: `base <= through`, the seal verifies under
    ///   `genesis.segment_key` with [`SignKind::Checkpoint`], `seal.last ==
    ///   through`, `seal.chain == chain`, `seal.commit >= through`;
    /// - `Sealed`: a quorum of identity-signed fence replies from distinct
    ///   members whose max `accepted` is `through` with chain `chain`.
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
                if self.through < genesis.base {
                    Err(CheckpointError::Malformed)
                } else if !verifies_checkpoint(batch_seal, genesis) {
                    Err(CheckpointError::BadSignature)
                } else if batch_seal.last != self.through || batch_seal.chain != self.chain {
                    Err(CheckpointError::SealMismatch)
                } else if batch_seal.commit < self.through {
                    Err(CheckpointError::Uncommitted)
                } else {
                    Ok(())
                }
            }
            CheckpointEvidence::Sealed {
                genesis,
                fence_certificate,
            } => fence_certificate
                .admits_for(
                    genesis.id(),
                    genesis.floor(),
                    &genesis.members,
                    self.through,
                    &self.chain,
                    false,
                    verifier,
                )
                .map_err(|_| CheckpointError::BadQuorum),
        }
    }

    /// The one checkpoint check (§0.2): [`Self::verify_evidence`], then the
    /// root object `root` fetches through `fetch` and its db, digest,
    /// `through` and chain are the checkpoint's. Returns the fetched root.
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

    /// Canonical bytes: db, through u64, chain 32, root 32, last_masking
    /// u64, then u8 0 `Committed` (header, batch seal) or u8 1 `Sealed`
    /// (header, fence certificate).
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
        exact(bytes, Self::read)
    }
}

/// A fork child's chain seed at its cut `cap` over `parent`:
/// `SHA-256(FORK_CHAIN_TAG ‖ parent.bytes() ‖ cap u64)`.
pub fn fork_chain(parent: &Checkpoint, cap: Lsn) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update(FORK_CHAIN_TAG);
    hasher.update(parent.bytes());
    hasher.update(cap.0.to_be_bytes());
    hasher.finalize().into()
}

/// SHA-256 of a root object's bytes.
pub fn root_digest(root: &[u8]) -> Digest32 {
    Sha256::digest(root).into()
}

// ---------------------------------------------------------------------------
// Root bases (§0.2)
// ---------------------------------------------------------------------------

/// What survived a declared loss: the newest checkpoint (whose evidence is
/// `Committed`, a flush point, or `Sealed`, an `E`), or, for a database
/// that never produced one, its birth basis.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DurablePoint {
    /// Created empty, lost before any checkpoint.
    Empty,
    /// A fork child lost before any checkpoint of its own.
    Fork { parent: Box<Checkpoint>, cap: Lsn },
    /// The newest checkpoint before the loss.
    Checkpoint(Box<Checkpoint>),
}

impl DurablePoint {
    pub fn checkpoint(&self) -> Option<&Checkpoint> {
        match self {
            DurablePoint::Checkpoint(cp) => Some(cp),
            _ => None,
        }
    }

    /// Canonical bytes: u8 tag (0 Empty, 1 Fork: parent, cap u64,
    /// 2 Checkpoint).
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

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        exact(bytes, Self::read)
    }
}

/// What a root is exact over. Every root names one. Nothing else exists.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RootBasis {
    /// `create`'s empty root: `through = 0`, [`EMPTY_CHAIN`], `last_masking = 0`.
    Empty,
    /// A root backed by one checkpoint (a parked or ended head, a flush root).
    Checkpoint(Box<Checkpoint>),
    /// A fork child: `through = cap <= parent.through`,
    /// `chain = fork_chain(parent, cap)`, `last_masking = min(parent.last_masking, cap)`.
    Fork { parent: Box<Checkpoint>, cap: Lsn },
    /// A cold re-root folding `>= 1` leaves onto `prev`:
    /// `through = prev.through + leaves.len()`,
    /// `chain = chain_fold_leaves(prev.chain, leaves)`.
    Reroot {
        prev: Box<Checkpoint>,
        leaves: Vec<Digest32>,
    },
    /// A declared loss: what survived, and the operator's evidence that a
    /// quorum is gone.
    Lost {
        durable: DurablePoint,
        evidence: LossEvidence,
    },
}

/// Whether `evidence` names more than `MEMBERS − QUORUM` distinct keepers,
/// so no quorum can still answer.
pub fn has_quorum_loss(evidence: &LossEvidence) -> bool {
    let distinct: std::collections::BTreeSet<KeeperId> = evidence.keepers.iter().copied().collect();
    distinct.len() > MEMBERS - QUORUM
}

fn check_checkpoint(
    cp: &Checkpoint,
    verifier: &dyn IdentityVerifier,
    fetch: Option<&dyn RootFetch>,
    fork: bool,
) -> LogResult<()> {
    let result = match fetch {
        Some(fetch) => cp.verify(verifier, fetch).map(|_| ()),
        None => cp.verify_evidence(verifier),
    };
    result.map_err(|e| match (fork, e) {
        (true, CheckpointError::RootMismatch) => LogError::ForkParent,
        (_, e) => e.into(),
    })
}

fn check_fork(
    parent: &Checkpoint,
    cap: Lsn,
    through: Lsn,
    chain: &Digest32,
    last_masking: Lsn,
    verifier: &dyn IdentityVerifier,
    fetch: Option<&dyn RootFetch>,
) -> LogResult<()> {
    if cap > parent.through
        || through != cap
        || *chain != fork_chain(parent, cap)
        || last_masking != parent.last_masking.min(cap)
    {
        return Err(LogError::InvalidBasis);
    }
    check_checkpoint(parent, verifier, fetch, true)
}

fn check_empty(through: Lsn, chain: &Digest32, last_masking: Lsn) -> LogResult<()> {
    if through.0 == 0 && *chain == EMPTY_CHAIN && last_masking.0 == 0 {
        Ok(())
    } else {
        Err(LogError::InvalidBasis)
    }
}

impl RootBasis {
    /// Whether this basis admits a root of `db` at `(through, chain,
    /// last_masking)` whose object bytes are `root` (absent for an `End`
    /// with no root). With `fetch`, each checkpoint runs
    /// [`Checkpoint::verify`]; without (a keeper at genesis),
    /// [`Checkpoint::verify_evidence`].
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
            RootBasis::Empty => check_empty(through, chain, last_masking),
            RootBasis::Checkpoint(cp) => {
                if cp.db != *db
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
                check_fork(parent, *cap, through, chain, last_masking, verifier, fetch)
            }
            RootBasis::Reroot { prev, leaves } => {
                if prev.db != *db || leaves.is_empty() {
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
                if !has_quorum_loss(evidence) {
                    return Err(LogError::UnprovenLoss);
                }
                match durable {
                    DurablePoint::Empty => check_empty(through, chain, last_masking),
                    DurablePoint::Fork { parent, cap } => {
                        check_fork(parent, *cap, through, chain, last_masking, verifier, fetch)
                    }
                    DurablePoint::Checkpoint(cp) => {
                        if cp.db != *db
                            || cp.through != through
                            || cp.chain != *chain
                            || cp.last_masking != last_masking
                            || !root.is_some_and(|r| cp.names(r))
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

    /// The checkpoint this basis carries directly, if any.
    pub fn checkpoint(&self) -> Option<&Checkpoint> {
        match self {
            RootBasis::Checkpoint(cp) => Some(cp),
            RootBasis::Lost { durable, .. } => durable.checkpoint(),
            _ => None,
        }
    }

    /// The `Reroot` basis of a cold re-root folding `leaves` onto a root
    /// at `(prev_through, prev_chain)` with basis `prev_basis`. Chained
    /// re-roots collapse onto the same `prev` checkpoint. Refuses a basis
    /// with no checkpoint of this database (`Empty`, `Fork`).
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
        let (prev, mut all) = match prev_basis {
            RootBasis::Checkpoint(cp) => (cp.clone(), Vec::new()),
            RootBasis::Reroot { prev, leaves } => (prev.clone(), leaves.clone()),
            RootBasis::Lost {
                durable: DurablePoint::Checkpoint(cp),
                ..
            } => (cp.clone(), Vec::new()),
            RootBasis::Empty | RootBasis::Fork { .. } | RootBasis::Lost { .. } => {
                return Err(LogError::InvalidBasis);
            }
        };
        all.extend(leaves);
        Ok(RootBasis::Reroot { prev, leaves: all })
    }

    /// Canonical bytes: u8 tag (0 Empty, 1 Checkpoint, 2 Fork: parent, cap
    /// u64, 3 Reroot: prev, u32 count, leaves, 4 Lost: durable, u8 keeper
    /// count, keepers u128, u32-length statement).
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

    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.put(&mut out);
        out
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
                let statement = Bytes::copy_from_slice(input.take(len)?);
                Some(RootBasis::Lost {
                    durable,
                    evidence: LossEvidence { keepers, statement },
                })
            }
            _ => None,
        }
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        exact(bytes, Self::read)
    }

    pub fn decode_prefix(bytes: &[u8]) -> Option<(Self, &[u8])> {
        let mut input = Cursor(bytes);
        let basis = Self::read(&mut input)?;
        Some((basis, input.0))
    }
}

/// A root object fetched by digest: its bytes (which must digest to the
/// checkpoint's `root`) and, decoded by the caller (roots are RTDB's
/// format), its database, `through`, chain and basis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedRoot {
    pub bytes: Bytes,
    pub db: DbRef,
    pub through: Lsn,
    pub chain: Digest32,
    pub basis: RootBasis,
}

/// Fetches an immutable root object of `db` by its digest, for
/// [`Checkpoint::verify`]. Synchronous: back it with a cache or a blocking
/// read.
pub trait RootFetch: Send + Sync {
    fn fetch_root(&self, db: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot>;
}

/// Fetches nothing: every [`Checkpoint::verify`] fails closed.
pub struct NoRoots;

impl RootFetch for NoRoots {
    fn fetch_root(&self, _db: &DbRef, _digest: &[u8; 32]) -> Option<FetchedRoot> {
        None
    }
}

// ---------------------------------------------------------------------------
// Head, Next, Fresh
// ---------------------------------------------------------------------------

/// A database's head register value under §0.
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
    /// Parked.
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

    /// The checkpoint a `Cold` or `End` head's basis carries, if any.
    pub fn checkpoint(&self) -> Option<&Checkpoint> {
        match self {
            Head::Cold { basis, .. } | Head::End { basis, .. } => basis.checkpoint(),
            Head::Hot { .. } => None,
        }
    }

    /// Checks a `Cold` or `End` head's basis ([`RootBasis::check`]).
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
            } => basis.check(
                db,
                *through,
                chain,
                *last_masking,
                Some(root),
                verifier,
                fetch,
            ),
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

    /// The highest position the head records.
    pub fn recorded(&self) -> Lsn {
        match self {
            Head::Hot { genesis, .. } => genesis.floor(),
            Head::Cold { through, .. } => *through,
            Head::End { end, .. } => *end,
        }
    }
}

/// What a seal installs.
#[allow(clippy::large_enum_variant)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Next {
    /// A new segment at `base = E + 1`, optionally carrying a handover
    /// checkpoint (`checkpoint.db == db`, `checkpoint.through <= E`).
    Hot {
        writer: KeyDigest,
        checkpoint: Option<Checkpoint>,
    },
    /// Park (`Hot → Cold`, `through == E`, no leaves: basis
    /// `Checkpoint(Sealed)`) or cold re-root (`Cold → Cold`, leaves folded:
    /// basis `Reroot`).
    Cold {
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        leaves: Vec<Digest32>,
        last_masking: Lsn,
    },
    /// Terminal. A declared loss (`lost`) needs `evidence` of a lost
    /// quorum; `durable` is the newest checkpoint, or `None` for the birth
    /// basis.
    End {
        root: Option<Bytes>,
        successor: Option<(PoolId, DbId)>,
        lost: bool,
        evidence: Option<LossEvidence>,
        durable: Option<Checkpoint>,
    },
}

/// What a fresh read answers from.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fresh {
    /// A hot head and one query of its segment. The one reader rule
    /// ([`Query::answerable`]): answer only from a response received after
    /// the read was invoked, from a quorum that is all unfenced and shows
    /// `commit >= target`.
    Hot {
        head: Versioned<Head>,
        segment: SegmentRef,
        query: Query,
    },
    /// A cold or ended head: its root is the answer.
    Settled(Versioned<Head>),
}

// ---------------------------------------------------------------------------
// Drop and roll (§0.1)
// ---------------------------------------------------------------------------

/// The drop rule (§0.1): segment S, ended at `end` (`E(S)`), may be dropped
/// only with a checkpoint whose `through >= end`.
pub fn drop_admitted(coverage: &Checkpoint, end: Lsn) -> bool {
    coverage.through >= end
}

/// The whole drop check a dropper runs before deleting `K_S`: the coverage
/// is of the segment's database, [`drop_admitted`], and verifies
/// ([`Checkpoint::verify`]). `Needed{through: end}` when the coverage falls
/// short.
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

/// Whether a segment open for `age` must roll: a writer self-seals onto a
/// new segment at least every `d_seg` ([`D_SEG`] by default).
pub fn roll_due(age: Duration, d_seg: Duration) -> bool {
    age >= d_seg
}

// ---------------------------------------------------------------------------
// The §0 LogApi
// ---------------------------------------------------------------------------

/// The `LogApi` with §0's types: the cutover's `LogApi`. Methods not listed
/// here (`head`, `query`, `predecessor`, `read`, `fence`, `feed`) keep
/// their current meaning with §0's [`Head`] and [`SegmentRef`].
pub trait IdealLogApi: Send + Sync {
    /// Sets the hook [`Checkpoint::verify`] fetches roots through.
    fn set_root_fetch(&self, roots: std::sync::Arc<dyn RootFetch>);

    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Option<Versioned<Head>>>>;

    /// A new database: `Cold{root, through 0, EMPTY_CHAIN, RootBasis::Empty}`.
    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>>;

    /// A head created from a root with any §0 basis (a fork child, a pool
    /// move's successor). The basis is checked ([`RootBasis::check`]).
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

    /// Fence and recover, prepare `next` (a genesis whose [`Predecessor`]
    /// is the head's checkpoint or sealed segment), CAS the head.
    fn seal<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>>;

    /// Seals each record's payload under `K_S` ([`seal_record_payload`])
    /// and appends the ciphertext in one keeper round trip.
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

    /// Reads and opens records (fetching `K_S`, cached at most [`L_KEY`]).
    fn read<'a>(
        &'a self,
        segment: &'a SegmentRef,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, LogResult<Page>>;

    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<FenceCertificate>>;

    /// A fresh read under the one reader rule (see [`Fresh::Hot`]).
    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Fresh>>;

    /// The writer's self-seal onto a new segment (new `K_S`, new writer
    /// key), optionally with a handover checkpoint. Hygiene, never a
    /// second reader rule.
    fn reseal<'a>(
        &'a self,
        db: &'a DbRef,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>>;

    /// Whether the writer must self-seal now: a member fenced or degraded,
    /// or the segment's age reached `D_seg` ([`roll_due`]).
    fn needs_reseal(&self, segment: SegmentId) -> bool;

    /// Writer only: a `Committed` checkpoint at committed `through` for
    /// the root object digesting to `root`.
    fn checkpoint(
        &self,
        segment: &SegmentRef,
        through: Lsn,
        root: Digest32,
        last_masking: Lsn,
    ) -> LogResult<Checkpoint>;

    /// Deletes `K_S`, then asks the keepers to drop the segment's bytes.
    /// Refused unless the segment is sealed and not needed by the head,
    /// and [`check_drop`] passes (`coverage.through >= E(S)`).
    fn drop_segment<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, LogResult<()>>;
}

// ---------------------------------------------------------------------------
// Segment data keys (§0.1)
// ---------------------------------------------------------------------------

/// 32 bytes of key material, zeroed on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct Key32([u8; 32]);

impl Key32 {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// A fresh random key.
    pub fn random() -> Result<Self, SegmentKeyError> {
        let mut bytes = [0; 32];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| SegmentKeyError::Unavailable("no system randomness".into()))?;
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for Key32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key32(..)")
    }
}

impl Drop for Key32 {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// A segment key as the key home hands it out, with how long it may be
/// cached (at most [`L_KEY`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentKey {
    pub key: Key32,
    pub valid_for: Duration,
}

/// Why a segment key operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegmentKeyError {
    /// The key was deleted (its segment dropped) and is gone for good.
    Punctured,
    /// No key was ever stored for the segment.
    NotFound,
    /// A key already exists for the segment (create-only).
    Conflict,
    /// The key home or KMS could not be reached; the call may have taken effect.
    Unavailable(String),
    /// Throttled or contended; nothing happened.
    Busy(String),
    /// Stored key material, or a sealed payload, does not decode or authenticate.
    Corrupt(String),
    /// A request the key home cannot represent.
    Invalid(String),
}

impl fmt::Display for SegmentKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Punctured => f.write_str("the segment key was deleted"),
            Self::NotFound => f.write_str("the segment key was not found"),
            Self::Conflict => f.write_str("a key already exists for this segment"),
            Self::Unavailable(m) => write!(f, "segment key unavailable: {m}"),
            Self::Busy(m) => write!(f, "segment key home busy: {m}"),
            Self::Corrupt(m) => write!(f, "segment key corrupt: {m}"),
            Self::Invalid(m) => write!(f, "segment key request invalid: {m}"),
        }
    }
}

impl std::error::Error for SegmentKeyError {}

/// The key-home object path of `pool`'s key-encryption key, which wraps
/// every segment key of the pool: `keys/<domain>/kek/<pool>`.
pub fn kek_path(domain: &str, pool: &PoolId) -> String {
    format!("keys/{domain}/kek/{}", pool.as_str())
}

/// The key-home object path of `segment`'s key: `keys/<domain>/seg/<segment>`
/// (segment as 32 hex digits).
pub fn segment_key_path(domain: &str, segment: SegmentId) -> String {
    format!("keys/{domain}/seg/{segment}")
}

/// The key home's per-segment data keys, stored at [`segment_key_path`]
/// and wrapped under the pool's key-encryption key (cached per node).
pub trait SegmentKeys: Send + Sync {
    /// Stores `key` for `segment` create-only. `Conflict` if a key
    /// exists, `Punctured` if one was deleted.
    fn create<'a>(
        &'a self,
        pool: &'a PoolId,
        segment: SegmentId,
        key: &'a Key32,
    ) -> BoxFuture<'a, Result<(), SegmentKeyError>>;

    /// `K_S` for `segment`, cacheable for `valid_for <= L_KEY`.
    /// `Punctured` once deleted, `NotFound` if never created.
    fn get<'a>(
        &'a self,
        pool: &'a PoolId,
        segment: SegmentId,
    ) -> BoxFuture<'a, Result<SegmentKey, SegmentKeyError>>;

    /// Deletes `K_S` for good (idempotent).
    fn delete<'a>(&'a self, segment: SegmentId) -> BoxFuture<'a, Result<(), SegmentKeyError>>;
}

enum KeyEntry {
    Live { pool: PoolId, key: Key32 },
    Deleted,
}

/// In-memory [`SegmentKeys`] for tests.
#[derive(Default)]
pub struct MemorySegmentKeys {
    entries: Mutex<HashMap<SegmentId, KeyEntry>>,
}

impl MemorySegmentKeys {
    pub fn new() -> Self {
        Self::default()
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<SegmentId, KeyEntry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `segment` holds a live key.
    pub fn has_live(&self, segment: SegmentId) -> bool {
        matches!(self.entries().get(&segment), Some(KeyEntry::Live { .. }))
    }

    /// Whether `segment`'s key was deleted.
    pub fn is_deleted(&self, segment: SegmentId) -> bool {
        matches!(self.entries().get(&segment), Some(KeyEntry::Deleted))
    }
}

impl SegmentKeys for MemorySegmentKeys {
    fn create<'a>(
        &'a self,
        pool: &'a PoolId,
        segment: SegmentId,
        key: &'a Key32,
    ) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        let result = {
            let mut entries = self.entries();
            match entries.get(&segment) {
                Some(KeyEntry::Live { .. }) => Err(SegmentKeyError::Conflict),
                Some(KeyEntry::Deleted) => Err(SegmentKeyError::Punctured),
                None => {
                    entries.insert(
                        segment,
                        KeyEntry::Live {
                            pool: pool.clone(),
                            key: key.clone(),
                        },
                    );
                    Ok(())
                }
            }
        };
        Box::pin(async move { result })
    }

    fn get<'a>(
        &'a self,
        pool: &'a PoolId,
        segment: SegmentId,
    ) -> BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
        let result = match self.entries().get(&segment) {
            Some(KeyEntry::Live { pool: stored, key }) if stored == pool => Ok(SegmentKey {
                key: key.clone(),
                valid_for: L_KEY,
            }),
            Some(KeyEntry::Live { .. }) => Err(SegmentKeyError::Corrupt(
                "the segment key belongs to another pool".into(),
            )),
            Some(KeyEntry::Deleted) => Err(SegmentKeyError::Punctured),
            None => Err(SegmentKeyError::NotFound),
        };
        Box::pin(async move { result })
    }

    fn delete<'a>(&'a self, segment: SegmentId) -> BoxFuture<'a, Result<(), SegmentKeyError>> {
        self.entries().insert(segment, KeyEntry::Deleted);
        Box::pin(async { Ok(()) })
    }
}

/// The AAD of a sealed record payload:
/// `PAYLOAD_TAG ‖ segment u128 ‖ position u64 ‖ masking u8`.
pub fn payload_aad(segment: SegmentId, position: Lsn, masking: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(PAYLOAD_TAG.len() + 16 + 8 + 1);
    out.extend_from_slice(PAYLOAD_TAG);
    out.extend_from_slice(&segment.0.to_be_bytes());
    out.extend_from_slice(&position.0.to_be_bytes());
    out.push(u8::from(masking));
    out
}

fn aead_key(key: &Key32) -> Result<LessSafeKey, SegmentKeyError> {
    UnboundKey::new(&CHACHA20_POLY1305, key.as_bytes())
        .map(LessSafeKey::new)
        .map_err(|_| SegmentKeyError::Invalid("ChaCha20-Poly1305 key".into()))
}

/// Seals a record payload under `K_S` with the given 96-bit nonce
/// (ChaCha20-Poly1305, AAD [`payload_aad`]). Output: `nonce ‖ ciphertext ‖
/// tag`. A nonce must never repeat under one key: use
/// [`seal_record_payload`] unless a test needs determinism.
pub fn seal_record_payload_with_nonce(
    key: &Key32,
    nonce: [u8; NONCE_LEN],
    segment: SegmentId,
    position: Lsn,
    masking: bool,
    plaintext: &[u8],
) -> Result<Vec<u8>, SegmentKeyError> {
    let aad = payload_aad(segment, position, masking);
    let mut body = plaintext.to_vec();
    aead_key(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&aad),
            &mut body,
        )
        .map_err(|_| SegmentKeyError::Invalid("the payload did not seal".into()))?;
    let mut out = Vec::with_capacity(NONCE_LEN + body.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&body);
    Ok(out)
}

/// Seals a record payload under `K_S` with a fresh random nonce, binding
/// the segment, position and masking bit.
pub fn seal_record_payload(
    key: &Key32,
    segment: SegmentId,
    position: Lsn,
    masking: bool,
    plaintext: &[u8],
) -> Result<Vec<u8>, SegmentKeyError> {
    let mut nonce = [0; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| SegmentKeyError::Unavailable("no system randomness".into()))?;
    seal_record_payload_with_nonce(key, nonce, segment, position, masking, plaintext)
}

/// Opens a payload sealed by [`seal_record_payload`] under the same key,
/// segment, position and masking bit. `Corrupt` on any mismatch or tamper.
pub fn open_record_payload(
    key: &Key32,
    segment: SegmentId,
    position: Lsn,
    masking: bool,
    sealed: &[u8],
) -> Result<Vec<u8>, SegmentKeyError> {
    if sealed.len() < NONCE_LEN + CHACHA20_POLY1305.tag_len() {
        return Err(SegmentKeyError::Corrupt(
            "shorter than nonce and tag".into(),
        ));
    }
    let (nonce, body) = sealed.split_at(NONCE_LEN);
    let nonce = Nonce::try_assume_unique_for_key(nonce)
        .map_err(|_| SegmentKeyError::Corrupt("nonce".into()))?;
    let aad = payload_aad(segment, position, masking);
    let mut body = body.to_vec();
    let plaintext = aead_key(key)?
        .open_in_place(nonce, Aad::from(&aad), &mut body)
        .map_err(|_| SegmentKeyError::Corrupt("the payload did not authenticate".into()))?;
    Ok(plaintext.to_vec())
}

/// A record's leaf under §0: plain `SHA-256` of its ciphertext record (the
/// sealed payload, which binds the masking bit in its AAD).
pub fn ciphertext_leaf(sealed: &[u8]) -> Digest32 {
    Sha256::digest(sealed).into()
}

#[cfg(test)]
mod tests;
