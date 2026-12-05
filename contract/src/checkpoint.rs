//! [`Checkpoint`]: the single proof that history of `db` up to `through`
//! (with `chain`, `last_masking`) is durable in `root`, and its evidence.
//!
//! A checkpoint's own checks ([`Checkpoint::verify_evidence`], the byte
//! form) are here. Building one from a segment and verifying it against its
//! fetched root ([`Checkpoint::verify`]) read the segment and the basis, so
//! they are in `crate::verify`.

use crate::codec::{Cursor, put_db};
use crate::identity::{DbRef, IdentityVerifier};
use crate::segment::{BatchSeal, Digest32, FenceCertificate, Lsn, SegmentHeader};
use logkeeper_law as law;
use logkeeper_law::CommittedVerdict;
use sha2::{Digest, Sha256};
use std::fmt;

const FORK_CHAIN_TAG: &[u8] = b"logkeeper/fork-chain/v1\0";

/// The root digest of a `Sealed` checkpoint built without a root (a rootless
/// `End`, such as a terminal seal from `Hot`): it names no root object, so
/// only [`Checkpoint::verify_evidence`] applies to it. To cover a drop of
/// that segment, the dropper flushes a root at `E` and re-wraps the same
/// evidence with that root's digest: the `Sealed` evidence binds
/// `(E, chain)`, not the root (API-v1 §4.6).
pub const NO_ROOT: Digest32 = [0; 32];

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

impl Checkpoint {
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
                let seal_valid = self.through >= genesis.base && batch_seal.verifies_batch(genesis);
                match law::committed_verdict(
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
                    crate::Admit::Fenced,
                    verifier,
                )
                .map_err(|_| CheckpointError::BadQuorum),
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

/// SHA-256 of a root reference's bytes.
pub fn root_digest(root: &[u8]) -> [u8; 32] {
    Sha256::digest(root).into()
}

/// Pure drop rule (`IDEAL.md` §0.1): segment `S`, ended at `end` (`E(S)`),
/// may be dropped only with a checkpoint whose `through >= end`.
pub fn drop_admitted(coverage: &Checkpoint, end: Lsn) -> bool {
    law::drop_covers(coverage.through.0, end.0)
}
