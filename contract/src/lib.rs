//! The log contract: the whole interface a consumer of Logkeeper sees
//! (`docs/endgame/CONTRACT.md`, IDEAL §0).
//!
//! The API is [`next::log`]: a database's head register (create, adopt,
//! seal), its segment (append, query, read, checkpoint, drop), one
//! [`next::log::Checkpoint`], one [`next::log::SignKind`], and the reference
//! [`next::log::MemoryLog`].
//!
//! [`segment_keys`] is the key-home seam for per-segment data keys (`K_S`),
//! implemented by `keyhome::SegmentKeys` and [`segment_keys::MemorySegmentKeys`].

use std::{future::Future, pin::Pin};

#[cfg(feature = "conformance")]
pub mod conformance;

pub mod next;
mod rules;
pub mod segment_keys;

pub use next::*;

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
