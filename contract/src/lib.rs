//! The journal contract: the whole interface a consumer of Logkeeper's
//! virtual logs sees (`docs/endgame/CONTRACT.md`).
//!
//! A journal is a set of virtual logs. A log is a totally ordered, durable,
//! fenced sequence of opaque records, carried by segments that Logkeeper
//! moves by itself. The API is defined in [`next`] and re-exported here.
//! Implementations: an in-memory reference, a single-file reference, and
//! Logkeeper's keeper client.

use std::{future::Future, pin::Pin};

#[cfg(feature = "conformance")]
pub mod conformance;

pub mod next;
pub mod spec;
mod timer;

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
