//! Record and identity types, and the r4 log API ([`log`]).
//!
//! The rev-3 journal (claim, release, tenures, extend, signed time) is
//! gone; `Genesis`, `GenesisSpec`, `StreamConfig`, `Scope`, `Durability`
//! and `Tenure` remain only as the data model of the history proofs
//! (`journal-history::attest`), which verify archived rev-3 histories.

use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::fmt;

pub use crate::{BoxFuture, Epoch, Lsn, MAX_APPEND_RECORDS, StreamId};

pub mod log;
mod tenure;

pub use tenure::Tenure;

/// A journal's identity, fixed by its anchor.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JournalId(pub u128);

/// SHA-256 of a node certificate's SubjectPublicKeyInfo. The transport derives
/// it from the authenticated peer; no message carries it as proof.
pub type KeyDigest = [u8; 32];

/// A node's id: the UUID its certificate names in the
/// `urn:logkeeper:node:<uuid>` SAN. Keepers record the claimer's node id
/// next to the tenure key; it is a redirect hint and decides nothing.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u128);

/// An opaque fair-share key. Keeper rounds and node I/O lanes serve share
/// keys by deficit round-robin, then logs within a share.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShareKey(pub u128);

/// A log's serving configuration, fixed at genesis and changed later only by
/// a holder-committed `Config` record (SPEC P4: install never reads a table).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StreamConfig {
    pub share: ShareKey,
    pub read_fanout: u16,
}

/// Longest cell or pool name, in bytes.
pub const MAX_SCOPE_NAME: usize = 255;

fn valid_scope_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_SCOPE_NAME
}

macro_rules! scope_name {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
        #[cfg_attr(feature = "serde", serde(try_from = "String", into = "String"))]
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            /// A name of 1 to `MAX_SCOPE_NAME` bytes.
            pub fn new(name: impl Into<String>) -> Option<Self> {
                let name = name.into();
                valid_scope_name(&name).then_some(Self(name))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = String;

            fn try_from(name: String) -> std::result::Result<Self, String> {
                Self::new(name).ok_or_else(|| concat!("invalid ", stringify!($name)).to_owned())
            }
        }

        impl From<$name> for String {
            fn from(name: $name) -> String {
                name.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}

scope_name!(
    /// A cell's name, as written in node certificates.
    CellId
);
scope_name!(
    /// A pool's name within its cell, as written in node certificates.
    PoolId
);

/// An isolation scope. A certificate is inside a scope when it names the
/// same cell and pool (SPEC §10.3).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scope {
    pub cell: CellId,
    pub pool: PoolId,
}

/// When an append is acknowledged.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Durability {
    /// At a keeper quorum of the tail segment.
    #[default]
    Quorum,
    /// Only once `View.archived` covers the batch (`ack_after_archive`).
    Archived,
}

/// Where a forked log starts (SPEC §5.7): the parent log, the parent
/// position it was forked at (the parent's `Announce` at `at`), and the
/// digest of the parent's top page (catalog root) at that position.
///
/// It is part of the child's root genesis, so of its log id. Keepers check
/// only its shape ([`ForkBasis::well_formed`]); they never read the parent.
/// Every later segment of the child carries it unchanged, and `View.fork`
/// reports it, so a reader of the child learns its basis from the log.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ForkBasis {
    pub parent: StreamId,
    pub at: Lsn,
    /// The parent's top-page (catalog root) digest at `at`.
    pub image: [u8; 32],
    /// A system-time cap in microseconds (RTDB's `Timestamp(i64)`); `None`
    /// is uncapped. Logkeeper only carries it: any value is well formed,
    /// with any `at`, and storage enforces what it means.
    pub cap: Option<i64>,
}

impl ForkBasis {
    /// The only check anyone but the forking caller makes: a nonzero parent
    /// id and a position naming a record (`at ≥ 1`).
    pub fn well_formed(&self) -> bool {
        self.parent.0 != 0 && self.at.0 >= 1
    }
}

/// Whether an optional fork basis is absent or well formed.
pub fn fork_well_formed(fork: &Option<ForkBasis>) -> bool {
    fork.as_ref().is_none_or(ForkBasis::well_formed)
}

/// What the caller chooses for a new log. Logkeeper fills in the ensemble,
/// the roster position and `base = 0` (CONTRACT §3).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GenesisSpec {
    /// Unique per incarnation; makes the StreamId unforgeable.
    pub nonce: u128,
    /// Who may claim Writer tenures and append.
    pub writer_scope: Scope,
    /// Who may read, in addition to `writer_scope`.
    pub reader_scope: Scope,
    /// Must satisfy `K·U + overhead ≤ quota_bytes` (SPEC §11.1).
    pub quota_bytes: u64,
    /// `q_W`: a claim over an unreleased tenure is granted only after this
    /// much quiet at a keeper quorum. Keepers refuse a genesis below the
    /// cell's `Q_cell`.
    pub quiet_ms: u64,
    /// `{share, read_fanout}`.
    pub config: StreamConfig,
    pub max_record_bytes: u32,
    pub max_batch_bytes: u32,
    pub durability: Durability,
    /// The basis of a forked log; `None` for a log created empty.
    pub fork: Option<ForkBasis>,
}

/// The root of a virtual log: its home journal and the caller's spec.
///
/// Its canonical bytes name the log: `StreamId = SHA-256(bytes)[..16]`, so
/// the caller knows the id before any I/O. Every segment genesis of the log
/// carries this id (the first one by its own fields, later ones in
/// `prev.log`), so it never changes across extends.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Genesis {
    journal: JournalId,
    spec: GenesisSpec,
}

/// Domain tag of the canonical root bytes.
const GENESIS_TAG: &[u8] = b"logkeeper/log-genesis/v4\0";

fn put_name(out: &mut Vec<u8>, name: &str) {
    out.push(u8::try_from(name.len()).expect("scope names are at most 255 bytes"));
    out.extend_from_slice(name.as_bytes());
}

fn put_scope(out: &mut Vec<u8>, scope: &Scope) {
    put_name(out, scope.cell.as_str());
    put_name(out, scope.pool.as_str());
}

/// The canonical fork field shared by the root and segment encodings:
/// u8 0, or 1 then parent u128, at u64, image 32 bytes, and the cap: u8 0,
/// or 1 then the i64 big-endian (two's complement).
pub fn put_fork(out: &mut Vec<u8>, fork: &Option<ForkBasis>) {
    match fork {
        None => out.push(0),
        Some(basis) => {
            out.push(1);
            out.extend_from_slice(&basis.parent.0.to_be_bytes());
            out.extend_from_slice(&basis.at.0.to_be_bytes());
            out.extend_from_slice(&basis.image);
            match basis.cap {
                None => out.push(0),
                Some(cap) => {
                    out.push(1);
                    out.extend_from_slice(&cap.to_be_bytes());
                }
            }
        }
    }
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.array()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.array()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.array()?))
    }

    fn u128(&mut self) -> Option<u128> {
        Some(u128::from_be_bytes(self.array()?))
    }

    fn name(&mut self) -> Option<String> {
        let len = usize::from(self.u8()?);
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }

    /// `Some(None)` for no fork, `None` for malformed bytes.
    fn fork(&mut self) -> Option<Option<ForkBasis>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(ForkBasis {
                parent: StreamId(self.u128()?),
                at: Lsn(self.u64()?),
                image: self.array()?,
                cap: match self.u8()? {
                    0 => None,
                    1 => Some(i64::from_be_bytes(self.array()?)),
                    _ => return None,
                },
            })),
            _ => None,
        }
    }

    fn scope(&mut self) -> Option<Scope> {
        Some(Scope {
            cell: CellId::new(self.name()?)?,
            pool: PoolId::new(self.name()?)?,
        })
    }
}

impl Genesis {
    pub fn new(journal: JournalId, spec: GenesisSpec) -> Self {
        Self { journal, spec }
    }

    /// The log's home journal: the journal of its first segment, fixed for
    /// the log's life. Archive objects of the log live under it.
    pub fn journal(&self) -> JournalId {
        self.journal
    }

    pub fn spec(&self) -> &GenesisSpec {
        &self.spec
    }

    /// Canonical bytes: tag, journal (u128), nonce (u128), writer scope,
    /// reader scope (each cell and pool as a u8 length and UTF-8 bytes),
    /// quota (u64), quiet (u64), share (u128), read fanout (u16), max record
    /// (u32), max batch (u32), durability (u8: 0 Quorum, 1 Archived), fork
    /// (u8 0, or 1 then parent u128, at u64, image 32 bytes and the cap: u8
    /// 0, or 1 then an i64 in two's complement). Integers are big-endian.
    pub fn bytes(&self) -> Vec<u8> {
        let spec = &self.spec;
        let mut out = GENESIS_TAG.to_vec();
        out.extend_from_slice(&self.journal.0.to_be_bytes());
        out.extend_from_slice(&spec.nonce.to_be_bytes());
        put_scope(&mut out, &spec.writer_scope);
        put_scope(&mut out, &spec.reader_scope);
        out.extend_from_slice(&spec.quota_bytes.to_be_bytes());
        out.extend_from_slice(&spec.quiet_ms.to_be_bytes());
        out.extend_from_slice(&spec.config.share.0.to_be_bytes());
        out.extend_from_slice(&spec.config.read_fanout.to_be_bytes());
        out.extend_from_slice(&spec.max_record_bytes.to_be_bytes());
        out.extend_from_slice(&spec.max_batch_bytes.to_be_bytes());
        out.push(match spec.durability {
            Durability::Quorum => 0,
            Durability::Archived => 1,
        });
        put_fork(&mut out, &spec.fork);
        out
    }

    /// Decodes exactly the canonical bytes.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Input(bytes.strip_prefix(GENESIS_TAG)?);
        let journal = JournalId(input.u128()?);
        let spec = GenesisSpec {
            nonce: input.u128()?,
            writer_scope: input.scope()?,
            reader_scope: input.scope()?,
            quota_bytes: input.u64()?,
            quiet_ms: input.u64()?,
            config: StreamConfig {
                share: ShareKey(input.u128()?),
                read_fanout: input.u16()?,
            },
            max_record_bytes: input.u32()?,
            max_batch_bytes: input.u32()?,
            durability: match input.u8()? {
                0 => Durability::Quorum,
                1 => Durability::Archived,
                _ => return None,
            },
            fork: input.fork()?,
        };
        input.0.is_empty().then_some(Self { journal, spec })
    }

    /// The virtual log's id.
    pub fn stream_id(&self) -> StreamId {
        let digest = Sha256::digest(self.bytes());
        let mut id = [0; 16];
        id.copy_from_slice(&digest[..16]);
        StreamId(u128::from_be_bytes(id))
    }
}

/// The stream a genesis creates.
pub fn stream_id(genesis: &Genesis) -> StreamId {
    genesis.stream_id()
}

/// One record of an append (CONTRACT §5a). `masking` is one opaque bit the
/// writer sets on records that change answers at older cuts; Logkeeper
/// carries it in clear in the record's frame header, never learns what it
/// means, and reports the highest masking position as `Head::End.last_masking` and
/// `Query.last_masking` (`log`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Record {
    pub bytes: Bytes,
    pub masking: bool,
}

impl Record {
    /// A record without the masking bit.
    pub fn plain(bytes: impl Into<Bytes>) -> Self {
        Self {
            bytes: bytes.into(),
            masking: false,
        }
    }

    /// A record with the masking bit.
    pub fn masking(bytes: impl Into<Bytes>) -> Self {
        Self {
            bytes: bytes.into(),
            masking: true,
        }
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
