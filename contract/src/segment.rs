//! A segment and what it records: positions ([`Lsn`]), records, the
//! [`SegmentHeader`] a writer's genesis signs, the ciphertext chain
//! ([`leaf_digest`], [`chain_step`] and the folds), the writer's
//! [`BatchSeal`], and the keepers' signed fence replies
//! ([`SignedFenced`], [`FenceCertificate`]).
//!
//! The checks a fence certificate passes against a segment are in
//! `crate::verify`: they answer with a `Refusal`, which sits above every
//! type it names.

use crate::codec::{Cursor, put_db, put_members, put_str};
use crate::feed_key::FeedKey;
use crate::identity::{
    DbRef, DomainId, IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId, KeyDigest, Member,
    NodeId,
};
use crate::sign::{SignKind, Signature, Signer, verify_signature};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::fmt;

/// A record's virtual position. The first record of a log is at 1; an
/// empty log's head is 0. Positions run on across segments.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Lsn(pub u64);

/// Most records in one `append`.
pub const MAX_APPEND_RECORDS: usize = 4096;

/// One record of an append. `masking` is one opaque bit the writer sets on
/// records that change answers at older cuts; Logkeeper never learns what it
/// means and reports the highest masking position in `Head` and `Query`.
///
/// Callers supply `plain_commit`, an opaque 32-byte commitment, with each
/// record. They own the salts and verify openings against plaintext.
/// A record as callers append and read it holds plaintext `bytes`. A record on
/// the log (at keepers, in a page's chain, in an inclusion proof) holds the
/// sealed bytes `masking u8 ‖ nonce ‖ ct ‖ tag`. The chain leaf binds
/// `Record.masking` directly, and the ciphertext also binds the bit in its
/// AEAD associated data. There `masking` must equal `bytes[0]` ([`Record::sealed`],
/// [`Record::masking_matches_sealed`]); keepers, readers and proof verifiers
/// refuse any sealed record where it does not.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Record {
    pub bytes: Bytes,
    pub masking: bool,
    pub plain_commit: Digest32,
}

impl Record {
    /// A record without the masking bit.
    pub fn plain(bytes: impl Into<Bytes>, plain_commit: Digest32) -> Self {
        Self {
            bytes: bytes.into(),
            masking: false,
            plain_commit,
        }
    }

    /// A record with the masking bit.
    pub fn masking(bytes: impl Into<Bytes>, plain_commit: Digest32) -> Self {
        Self {
            bytes: bytes.into(),
            masking: true,
            plain_commit,
        }
    }

    /// A sealed record (`masking u8 ‖ nonce ‖ ct ‖ tag`) with its masking
    /// bit derived from the leading byte, or `None` if that byte is not `0`
    /// or `1` (or the bytes are empty).
    pub fn sealed(bytes: impl Into<Bytes>, plain_commit: Digest32) -> Option<Self> {
        let bytes = bytes.into();
        let masking = sealed_masking(&bytes)?;
        Some(Self {
            bytes,
            masking,
            plain_commit,
        })
    }

    /// Whether this sealed record's `masking` equals its leading byte: the
    /// single source of the bit on the log, which the leaf digest binds.
    pub fn masking_matches_sealed(&self) -> bool {
        logkeeper_law::masking_bound(self.masking, self.bytes.first().copied())
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

impl AsRef<[u8]> for Record {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// The format of segment geneses and head values this build writes and
/// reads (L8). A keeper or node refuses any format it does not know.
/// Format 21 binds `Record.masking` directly into the ciphertext chain.
/// Format 22 adds the storage domain to the genesis and header (R88).
pub const LOG_FORMAT: u16 = 22;

/// A segment's member count: one keeper per zone.
pub const MEMBERS: usize = 3;

/// A quorum of a segment: any two of its three members.
pub const QUORUM: usize = 2;

/// A segment's id: first 16 bytes of `SHA-256("logkeeper/segment/v22\0" ‖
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

const SEGMENT_TAG: &[u8] = b"logkeeper/segment/v22\0";

const CHAIN_TAG: &[u8] = b"logkeeper/chain/v1\0";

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
    /// The storage domain (R88), as in [`SegmentGenesis::domain`].
    pub domain: DomainId,
    pub feed_key: FeedKey,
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
        put_str(out, self.domain.as_str());
        self.feed_key.put(out);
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

    /// First 16 bytes of `SHA-256("logkeeper/segment/v22\0" ‖ canonical header)`.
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

/// A sealed record's leaf digest, binding its masking bit and ciphertext.
pub fn leaf_digest(record: &Record) -> Digest32 {
    ciphertext_leaf(record.masking, &record.bytes)
}

/// A segment's chain digest at `base - 1`: `SHA-256("logkeeper/chain/v1\0" ‖
/// segment id)`.
pub fn chain_base(segment: SegmentId) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update(CHAIN_TAG);
    hasher.update(segment.0.to_be_bytes());
    hasher.finalize().into()
}

/// The chain digest of the empty history (`ColdImage::cut.chain` at empty birth,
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

/// The segment writer's Ed25519 signature over `(segment, last,
/// previous_last, previous, chain, plain_root, commit)` (HEADS-v1 H1). Signed with
/// [`SignKind::Batch`] for append and beacon batches and for the
/// `CheckpointEvidence::Committed` seal.
///
/// The seals of a segment form a hash chain: `previous_last` is the last
/// position of the previous batch (`base - 1` for the first) and `previous`
/// the chain digest there (`chain_base(segment)` for the first), so a seal's
/// batch is `(previous_last, last]`. The empty beacon of a segment with no
/// batch has `previous_last == last == base - 1` and `previous == chain ==
/// chain_base(segment)`. Its plaintext root is `EMPTY_PLAIN_ROOT`.
/// Re-signing a batch end keeps its span, chain digests and plaintext root.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BatchSeal {
    pub last: Lsn,
    pub previous_last: Lsn,
    pub previous: Digest32,
    pub chain: Digest32,
    pub plain_root: Digest32,
    pub commit: Lsn,
    pub signature: Signature,
}

/// Size of a [`BatchSeal`]'s canonical bytes:
/// `last ‖ previous_last ‖ previous ‖ chain ‖ plain_root ‖ commit ‖ signature`.
pub const BATCH_SEAL_BYTES: usize = 8 + 8 + 32 + 32 + 32 + 8 + 64;

impl BatchSeal {
    /// Canonical payload bytes (without the [`SignKind`] prefix):
    /// `segment u128 ‖ last u64 ‖ previous_last u64 ‖ previous 32 ‖ chain 32 ‖ plain_root 32 ‖ commit u64`.
    pub fn payload(
        segment: SegmentId,
        last: Lsn,
        previous_last: Lsn,
        previous: &Digest32,
        chain: &Digest32,
        plain_root: &Digest32,
        commit: Lsn,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(16 + 8 + 8 + 32 + 32 + 32 + 8);
        out.extend_from_slice(&segment.0.to_be_bytes());
        out.extend_from_slice(&last.0.to_be_bytes());
        out.extend_from_slice(&previous_last.0.to_be_bytes());
        out.extend_from_slice(previous);
        out.extend_from_slice(chain);
        out.extend_from_slice(plain_root);
        out.extend_from_slice(&commit.0.to_be_bytes());
        out
    }

    /// This seal's own payload for `segment`.
    pub fn payload_of(&self, segment: SegmentId) -> Vec<u8> {
        Self::payload(
            segment,
            self.last,
            self.previous_last,
            &self.previous,
            &self.chain,
            &self.plain_root,
            self.commit,
        )
    }

    /// Signs a batch, beacon, or committed-checkpoint seal with [`SignKind::Batch`].
    #[allow(clippy::too_many_arguments)]
    pub fn sign_batch(
        signer: &Signer,
        segment: SegmentId,
        last: Lsn,
        previous_last: Lsn,
        previous: Digest32,
        chain: Digest32,
        plain_root: Digest32,
        commit: Lsn,
    ) -> Self {
        let payload = Self::payload(
            segment,
            last,
            previous_last,
            &previous,
            &chain,
            &plain_root,
            commit,
        );
        Self {
            last,
            previous_last,
            previous,
            chain,
            plain_root,
            commit,
            signature: Signature(signer.sign(SignKind::Batch, &payload)),
        }
    }

    /// Whether this seal verifies under `genesis.segment_key` for `genesis.id()`
    /// with [`SignKind::Batch`].
    pub fn verifies_batch(&self, genesis: &SegmentHeader) -> bool {
        verify_signature(
            &genesis.segment_key,
            SignKind::Batch,
            &self.payload_of(genesis.id()),
            &self.signature.0,
        )
    }

    /// HEADS-v1 H1: whether this seal's span is well formed for a segment
    /// based at `base` (`logkeeper_law::seal_span_valid`).
    pub fn span_valid(&self, base: Lsn) -> bool {
        logkeeper_law::seal_span_valid(base.0, self.previous_last.0, self.last.0)
    }

    /// HEADS-v1 H8, H9: whether this seal's batch holds `at`
    /// (`previous_last < at <= last`).
    pub fn holds(&self, at: Lsn) -> bool {
        logkeeper_law::seal_holds(self.previous_last.0, self.last.0, at.0)
    }

    /// HEADS-v1 H4: whether this seal links onto `before`, the seal of the
    /// batch just before it (`logkeeper_law::seal_link`).
    pub fn links_onto(&self, before: &BatchSeal) -> bool {
        logkeeper_law::seal_link(
            before.last.0,
            self.last.0,
            self.previous_last.0,
            self.previous == before.chain,
        )
    }

    /// HEADS-v1 H7: whether this seal and `other` equivocate
    /// (`logkeeper_law::seals_equivocate`). Meaningful only for two seals of
    /// one segment that both verified under its writer key; the caller
    /// checks both.
    pub fn equivocates(&self, other: &BatchSeal) -> bool {
        let span = |seal: &BatchSeal| logkeeper_law::SealSpan {
            previous_last: seal.previous_last.0,
            last: seal.last.0,
        };
        logkeeper_law::seals_equivocate(
            span(self),
            span(other),
            self.previous == other.previous,
            self.chain == other.chain && self.plain_root == other.plain_root,
            other.previous == self.chain,
            self.previous == other.chain,
        )
    }

    /// HEADS-v1 H1: whether this seal is a re-signature of `held`, a seal
    /// ending at the same `last`: it keeps `held`'s `previous_last`,
    /// `previous`, `chain` and `plain_root`, only `commit` may differ
    /// (`logkeeper_law::reseal_admission`). A seal at another `last` is not
    /// a re-signature of `held`. When this is false at one `last`, the two
    /// seals equivocate (`equivocates`).
    pub fn reseals(&self, held: &BatchSeal) -> bool {
        self.last == held.last
            && matches!(
                logkeeper_law::reseal_admission(
                    held.previous_last.0,
                    self.previous_last.0,
                    self.previous == held.previous,
                    self.chain == held.chain && self.plain_root == held.plain_root,
                ),
                logkeeper_law::ResealAdmission::Admit
            )
    }

    pub fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.last.0.to_be_bytes());
        out.extend_from_slice(&self.previous_last.0.to_be_bytes());
        out.extend_from_slice(&self.previous);
        out.extend_from_slice(&self.chain);
        out.extend_from_slice(&self.plain_root);
        out.extend_from_slice(&self.commit.0.to_be_bytes());
        out.extend_from_slice(&self.signature.0);
    }

    pub(crate) fn read(input: &mut Cursor<'_>) -> Option<Self> {
        Some(Self {
            last: Lsn(input.u64()?),
            previous_last: Lsn(input.u64()?),
            previous: input.array()?,
            chain: input.array()?,
            plain_root: input.array()?,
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
    pub signature: IdentitySignature,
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
        let keeper = KeeperId(signer.node().0);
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

/// The evidence a fence admission requires.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Admit {
    /// A signed quorum identifies the recovered cut.
    Fenced,
    /// The declared-loss cut may fall back to the segment base.
    Lost,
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
                        let (signature, rest) = IdentitySignature::take(input.0)?;
                        input.0 = rest;
                        signature
                    },
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { replies })
    }

    pub fn end(&self) -> Option<(Lsn, Digest32)> {
        self.replies
            .iter()
            .max_by_key(|r| r.accepted)
            .map(|r| (r.accepted, r.chain))
    }
}

/// The masking bit a sealed record carries in its leading byte (`0` or `1`),
/// or `None` if the record is empty or its leading byte is neither.
pub fn sealed_masking(sealed: &[u8]) -> Option<bool> {
    logkeeper_law::masking_of(sealed.first().copied())
}

/// `SHA-256(record.masking as u8 ‖ sealed)`. The first byte commits directly
/// to the bit used to update `last_masking`, even without the segment key.
pub fn ciphertext_leaf(masking: bool, sealed: &[u8]) -> Digest32 {
    let mut hasher = Sha256::new();
    hasher.update([u8::from(masking)]);
    hasher.update(sealed);
    hasher.finalize().into()
}
