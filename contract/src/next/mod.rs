//! The minimal journal contract. Each journal handle represents a fresh writer session.

use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::{fmt, time::Duration};

pub use crate::{BoxFuture, Epoch, Identity, Lsn, MAX_APPEND_RECORDS, StreamId};

mod guard;
mod reference;
mod storage;
mod tenure;

pub use guard::Guard;
pub use reference::{FileJournal, Limits, MemoryJournal};
pub use tenure::Tenure;

/// The canonical bytes that identify a stream.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Genesis(Bytes);

impl Genesis {
    pub fn new(bytes: Bytes) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &Bytes {
        &self.0
    }

    pub fn stream_id(&self) -> StreamId {
        let digest = Sha256::digest(&self.0);
        let mut id = [0; 16];
        id.copy_from_slice(&digest[..16]);
        StreamId(u128::from_be_bytes(id))
    }
}

/// The stream a genesis creates.
pub fn stream_id(genesis: &Genesis) -> StreamId {
    genesis.stream_id()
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

pub trait Reader: Send + Sync {
    fn head(&self, stream: StreamId, mode: Mode) -> BoxFuture<'_, Result<View>>;

    /// Reads a committed slice. A page may lag the head, and an ended page never waits for records.
    fn read(
        &self,
        stream: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Page>>;
}

pub trait Journal: Reader {
    /// Creates the stream named by the genesis. Repeating creation is idempotent until it ends.
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>>;

    /// Installs the caller's seal and returns the head, including any adopted records.
    ///
    /// The same session can re-seal its epoch. Another session needs a higher epoch.
    /// Seals remain available after an end and return the final size.
    /// A quiet guard may return `Active` while a competing Writer promise is
    /// below both the requested interval and the genesis quiet period.
    /// First promises and exact retries are exempt.
    fn seal(&self, stream: StreamId, epoch: Epoch, guard: Guard) -> BoxFuture<'_, Result<Lsn>>;

    /// Appends a contiguous batch under the caller's seal. Retained retries must match
    /// both the original epoch and bytes. A definite refusal commits none of the batch.
    fn append(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Bytes>,
    ) -> BoxFuture<'_, Result<Lsn>>;

    /// Advances the retained floor through `through` under the caller's seal.
    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>>;

    /// Permanently ends the stream if `size` equals the head under the caller's seal.
    /// Repeating the same cut is idempotent.
    fn end(&self, stream: StreamId, epoch: Epoch, size: Lsn) -> BoxFuture<'_, Result<()>>;
}

#[cfg(test)]
mod tests;
