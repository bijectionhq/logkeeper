//! The journal contract: the whole interface a consumer of an ordered, fenced stream journal sees.
//!
//! A journal is a set of streams. A stream is a totally ordered, durable, fenced sequence of opaque records.
//! The semantics of every verb and the five contract properties are in Logkeeper's `verification/target-journal.md`, section 10.1.
//! Implementations: an in-memory reference, a single-file reference, and Logkeeper's writer client.

use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::{
    fmt,
    future::Future,
    hash::{Hash, Hasher},
    pin::Pin,
    time::Duration,
};

#[cfg(feature = "conformance")]
pub mod conformance;

mod file;
mod key;
pub mod next;
pub mod reference;
pub mod spec;
mod state;
mod timer;

pub use key::{KeyedGenesis, StreamKey};

/// A stream's identity. Never reused after `delete`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamId(pub u128);

/// The authenticated caller identity associated with a journal handle.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Identity(Bytes);

impl Identity {
    pub const fn from_static(uri: &'static str) -> Self {
        Self(Bytes::from_static(uri.as_bytes()))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("identity is UTF-8")
    }
}

impl From<&str> for Identity {
    fn from(uri: &str) -> Self {
        Self(Bytes::copy_from_slice(uri.as_bytes()))
    }
}

impl From<String> for Identity {
    fn from(uri: String) -> Self {
        Self(Bytes::from(uri))
    }
}

/// The writer fence. A stream accepts appends only under its sealed epoch.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Epoch(pub u64);

/// A record's position. The first record of a stream is at 1; an empty stream's head is 0.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Lsn(pub u64);

/// The bytes that create a stream. A stream's ID is the digest of its
/// genesis, so the consumer knows the ID before any I/O, and one ID can never
/// name two histories. The structure belongs to `journal-history`; reference
/// journals accept any bytes.
#[derive(Clone, Debug)]
pub struct Genesis(Bytes);

impl Genesis {
    pub fn new(bytes: Bytes) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &Bytes {
        &self.0
    }

    /// Opaque geneses use the digest of their bytes. A keyed genesis keeps the
    /// address of its stable key across changes in who certified its opening.
    pub fn stream_id(&self) -> StreamId {
        if let Some(keyed) = self.keyed() {
            return keyed.stream_id();
        }
        let digest = Sha256::digest(&self.0);
        StreamId(u128::from_be_bytes(
            digest[..16]
                .try_into()
                .expect("a SHA-256 digest has 32 bytes"),
        ))
    }

    pub fn from_opening(key: StreamKey, placement: &Genesis, opening: &[u8]) -> Option<Self> {
        Some(Self(key::encode(
            key,
            placement.as_bytes(),
            opening,
            false,
        )?))
    }

    pub fn from_namespace_opening(
        key: StreamKey,
        placement: &Genesis,
        opening: &[u8],
    ) -> Option<Self> {
        Some(Self(key::encode(key, placement.as_bytes(), opening, true)?))
    }

    pub fn keyed(&self) -> Option<KeyedGenesis<'_>> {
        key::decode(self.as_bytes())
    }

    /// The bytes bound by a chain's first link. A retry can carry different
    /// valid shares authenticating the same exact opening.
    pub fn binding_bytes(&self) -> &[u8] {
        self.keyed()
            .map_or_else(|| self.as_bytes().as_ref(), |keyed| keyed.binding_bytes())
    }
}

impl PartialEq for Genesis {
    fn eq(&self, other: &Self) -> bool {
        self.binding_bytes() == other.binding_bytes()
    }
}

impl Eq for Genesis {}

impl Hash for Genesis {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.binding_bytes().hash(state);
    }
}

/// The stream a genesis creates.
pub fn stream_id(genesis: &Genesis) -> StreamId {
    genesis.stream_id()
}

/// Most records in one `append`.
pub const MAX_APPEND_RECORDS: usize = 4096;

/// A page of committed records.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// The first LSN retained at the source of this page.
    pub floor: Lsn,
    /// Committed records, in LSN order, contiguous from the requested start.
    pub records: Vec<(Lsn, Bytes)>,
    /// The committed position observed at the source of this page.
    pub head: Lsn,
}

/// Every way a journal call can fail.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalError {
    /// A higher epoch has sealed the stream, or another identity sealed this epoch.
    Fenced { current: Epoch },
    /// `at` is not the next LSN, a different record is committed at a position
    /// the batch overlaps, or the batch is empty.
    Conflict { head: Lsn },
    /// The requested start is unavailable and is below an observed retained floor.
    Trimmed { floor: Lsn },
    /// A record exceeds the per-record byte limit, or the batch exceeds its
    /// byte or record limit. `max` is the limit exceeded.
    TooLarge { max: usize },
    /// The stream's byte quota is exhausted. `trim` frees space and never needs space.
    Full { floor: Lsn },
    /// The stream does not exist.
    NotFound,
    /// The stream was deleted. Its identity is never reused.
    Deleted,
    /// Retry. The outcome of a mutation may be unknown.
    Unavailable,
    /// Served data failed verification.
    Corrupted,
}

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for JournalError {}

pub type Result<T> = std::result::Result<T, JournalError>;
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The ordered, fenced stream journal.
pub trait Journal: Send + Sync {
    /// Creates the stream `genesis` names and returns its ID, `genesis.stream_id()`.
    /// Idempotent: an identical genesis returns the same stream. Refused with
    /// `Deleted` after that stream's `delete`.
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>>;
    /// Fences every append under a lower epoch and returns the head.
    fn seal(&self, stream: StreamId, epoch: Epoch) -> BoxFuture<'_, Result<Lsn>>;
    /// Commits `records` at `at ..= at + n - 1` iff `epoch` is sealed by this
    /// caller and `at` is the next LSN, and returns the last LSN.
    ///
    /// A definite error means no record of the batch committed. `Unavailable`
    /// means any prefix of it may have committed. The identical batch at the
    /// same `at` completes it: the retained overlap must match exactly, and
    /// the rest is appended. A different record at an overlapping position,
    /// or an empty batch, returns `Conflict`.
    fn append(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Bytes>,
    ) -> BoxFuture<'_, Result<Lsn>>;
    /// Reads committed records from one snapshot in `[from, from + max)`, waiting
    /// up to `wait` when `from` exceeds the observed head. The page can lag
    /// `head()` and can include records already trimmed elsewhere.
    fn read(
        &self,
        stream: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Page>>;
    /// A linearizable head.
    fn head(&self, stream: StreamId) -> BoxFuture<'_, Result<Lsn>>;
    /// Discards records up to and including `through`. Only the sealed epoch may trim.
    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>>;
    /// Deletes the stream permanently.
    fn delete(&self, stream: StreamId) -> BoxFuture<'_, Result<()>>;
}

#[cfg(test)]
mod test_support;
