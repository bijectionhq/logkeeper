//! The log contract: the whole interface a consumer of Logkeeper sees
//! (`docs/endgame/CONTRACT.md`, SPEC r4).
//!
//! The API is [`next::log`]: a database's head register (create, adopt,
//! seal), its segment (append, query, read, beacon) and the reference
//! [`next::log::MemoryLog`]. [`next`] also keeps the record and identity
//! types the history proofs (`journal-history`) are written over: `Record`
//! with its masking bit, `ForkBasis`, the rev-3 `Genesis` and `Tenure`
//! that archived histories carry.

use std::{future::Future, pin::Pin};

#[cfg(feature = "conformance")]
pub mod conformance;

pub mod next;

pub use next::*;

/// A virtual log's identity: the digest of its root genesis. Never reused.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamId(pub u128);

/// The writer fence. A stream accepts appends only under its sealed epoch.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Epoch(pub u64);

/// A record's virtual position. The first record of a log is at 1; an
/// empty log's head is 0. Positions run on across segments.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Lsn(pub u64);

/// Most records in one `append`.
pub const MAX_APPEND_RECORDS: usize = 4096;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[cfg(test)]
mod test_support;
