//! The journal contract after the endgame cutover (`docs/endgame/CONTRACT.md`).
//!
//! A stream is a virtual log: a chain of segments that Logkeeper moves by
//! itself. Positions are virtual and never reset. A handle belongs to one node,
//! authenticated by its certificate; the keepers record the key digest that
//! sealed a Writer tenure and accept writer requests only from that key.

use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::{fmt, time::Duration};

pub use crate::{BoxFuture, Epoch, Lsn, MAX_APPEND_RECORDS, StreamId};

mod guard;
mod reference;
mod storage;
mod tenure;

pub use guard::Guard;
pub use reference::{FileJournal, Limits, MemoryJournal};
pub use tenure::Tenure;

/// A journal's identity, fixed by its anchor.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JournalId(pub u128);

/// SHA-256 of a node certificate's SubjectPublicKeyInfo. The transport derives
/// it from the authenticated peer; no message carries it as proof.
pub type KeyDigest = [u8; 32];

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

/// What the caller chooses for a new log. Logkeeper fills in the ensemble,
/// the roster position and `base = 0` (CONTRACT §3).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GenesisSpec {
    /// Unique per incarnation; makes the StreamId unforgeable.
    pub nonce: u128,
    /// Who may seal Writer tenures and append.
    pub writer_scope: Scope,
    /// Who may read, in addition to `writer_scope`.
    pub reader_scope: Scope,
    /// Must satisfy `K·U + overhead ≤ quota_bytes` (SPEC §11.1).
    pub quota_bytes: u64,
    /// The q_W guard for this stream.
    pub quiet_ms: u64,
    pub max_record_bytes: u32,
    pub max_batch_bytes: u32,
    pub durability: Durability,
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
const GENESIS_TAG: &[u8] = b"logkeeper/log-genesis/v1\0";

fn put_name(out: &mut Vec<u8>, name: &str) {
    out.push(u8::try_from(name.len()).expect("scope names are at most 255 bytes"));
    out.extend_from_slice(name.as_bytes());
}

fn put_scope(out: &mut Vec<u8>, scope: &Scope) {
    put_name(out, scope.cell.as_str());
    put_name(out, scope.pool.as_str());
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
    /// quota (u64), quiet (u64), max record (u32), max batch (u32),
    /// durability (u8: 0 Quorum, 1 Archived). Integers are big-endian.
    pub fn bytes(&self) -> Vec<u8> {
        let spec = &self.spec;
        let mut out = GENESIS_TAG.to_vec();
        out.extend_from_slice(&self.journal.0.to_be_bytes());
        out.extend_from_slice(&spec.nonce.to_be_bytes());
        put_scope(&mut out, &spec.writer_scope);
        put_scope(&mut out, &spec.reader_scope);
        out.extend_from_slice(&spec.quota_bytes.to_be_bytes());
        out.extend_from_slice(&spec.quiet_ms.to_be_bytes());
        out.extend_from_slice(&spec.max_record_bytes.to_be_bytes());
        out.extend_from_slice(&spec.max_batch_bytes.to_be_bytes());
        out.push(match spec.durability {
            Durability::Quorum => 0,
            Durability::Archived => 1,
        });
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
            max_record_bytes: input.u32()?,
            max_batch_bytes: input.u32()?,
            durability: match input.u8()? {
                0 => Durability::Quorum,
                1 => Durability::Archived,
                _ => return None,
            },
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

/// Where `extend` continues a log: a journal and the scopes of the new tail.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Placement {
    pub journal: JournalId,
    pub writer_scope: Scope,
    pub reader_scope: Scope,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Confirm the current view, including whether the caller holds its seal.
    Linearizable,
    /// Observe a committed cut covering previous acknowledgements without contacting the writer.
    Acknowledged,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub head: Lsn,
    pub floor: Lsn,
    pub epoch: Option<Epoch>,
    pub tenure: Option<Tenure>,
    /// True exactly when the caller's writer session holds this linearizable view.
    pub mine: bool,
    pub ended: bool,
    /// Exact for the current holding session. Other callers may receive an estimate or no count.
    pub retained_bytes: Option<u64>,
    /// The key that sealed the current tenure.
    pub writer: Option<KeyDigest>,
    /// The highest virtual position whose slice is confirmed on object
    /// storage. Monotone.
    pub archived: Lsn,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub floor: Lsn,
    pub head: Lsn,
    pub ended: bool,
    pub records: Vec<(Lsn, Bytes)>,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalError {
    /// A witnessed promise at or above the requested epoch and its tenure.
    Fenced {
        current: Epoch,
        tenure: Tenure,
    },
    /// A competing guarded Writer seal was refused before it could commit.
    Active {
        quiet_ms: u64,
    },
    Conflict {
        head: Lsn,
    },
    Trimmed {
        floor: Lsn,
    },
    TooLarge {
        max: usize,
    },
    Full,
    /// Definite: no keeper of the round may have accepted. The caller's
    /// certificate is outside the stream's scope, or is not the key that
    /// sealed the epoch, or `extend` names a placement it may not create on.
    Unauthorized,
    NotFound,
    Ended {
        size: Lsn,
    },
    /// A mutation may have taken effect, including an admissible prefix of an append.
    Unavailable,
    /// Served data failed verification.
    Corrupted,
}

impl fmt::Display for JournalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, formatter)
    }
}

impl std::error::Error for JournalError {}

pub type Result<T> = std::result::Result<T, JournalError>;

/// Read access: admitted for certificates in `writer_scope ∪ reader_scope`.
pub trait Reader: Send + Sync {
    /// `Linearizable` is `head_lin`: it reflects `End`, so a reader never
    /// serves an ended incarnation as current.
    fn head(&self, stream: StreamId, mode: Mode) -> BoxFuture<'_, Result<View>>;

    /// Reads a committed slice. A page may lag the head, and an ended page never waits for records.
    /// Positions below the keeper floor return `Trimmed`; the archive is not a read path.
    fn read(
        &self,
        stream: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Page>>;
}

pub trait Journal: Reader {
    /// Creates the virtual log named by the genesis. Repeating creation is idempotent until it ends.
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>>;

    /// Installs the caller's seal on the log's tail segment and returns the
    /// head, including any adopted records.
    ///
    /// A Writer seal is admitted only for a certificate in `writer_scope`;
    /// the keepers record its key digest in the tenure.
    /// The same session can re-seal its epoch. Another session needs a higher epoch.
    /// Seals remain available after an end and return the final size.
    /// A quiet guard may return `Active` while a competing Writer promise is
    /// below both the requested interval and the genesis quiet period.
    /// First promises and exact retries are exempt.
    fn seal(&self, stream: StreamId, epoch: Epoch, guard: Guard) -> BoxFuture<'_, Result<Lsn>>;

    /// Appends a contiguous batch under the caller's seal. Retained retries must match
    /// both the original epoch and bytes. A definite refusal commits none of the batch.
    /// Under `Durability::Archived` it returns only once `archived` covers the batch.
    fn append(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Bytes>,
    ) -> BoxFuture<'_, Result<Lsn>>;

    /// Advances the retained floor through `through` under the caller's seal.
    /// Logkeeper trims and forgets whole segments behind it by itself.
    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>>;

    /// Permanently ends the stream if `size` equals the head under the caller's seal.
    /// Repeating the same cut is idempotent.
    fn end(&self, stream: StreamId, epoch: Epoch, size: Lsn) -> BoxFuture<'_, Result<()>>;

    /// Under the caller's Writer seal: seal the tail segment, then continue
    /// the virtual log on `to`. Positions, StreamId and history are
    /// preserved. Returns the head at the boundary. Used only for placement
    /// changes (a cross-cell or pool move); Logkeeper extends by itself for
    /// keeper loss, drain and overload.
    fn extend(&self, stream: StreamId, epoch: Epoch, to: Placement) -> BoxFuture<'_, Result<Lsn>>;
}

#[cfg(test)]
mod tests;
