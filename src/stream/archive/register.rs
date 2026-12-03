//! The log's archive `hint`: a P4 register object (SPEC P4, the OD-SP21
//! pattern; `A2:274`) holding the newest witnessed segment's genesis.
//!
//! **Shape.** The register of `log` is the set of create-only version
//! objects `hint/<base>-<seg>` under the log's prefix. A version is named by
//! its value: `seg` is the digest of the genesis bytes it holds, so a
//! version can only ever hold one value (P2, L2), and a re-creation with the
//! same bytes is harmless.
//!
//! **Law.** The register's value is its greatest *valid* version by
//! `(base, seg)`: the object decodes to a successor genesis of `log` that
//! starts at `base` and digests to `seg`. That makes it a max-register:
//!
//! - `put_if(k, stored.base < v.base, v)` is [`Archive::advance_hint`]: read
//!   the value, and create the version only if it starts above it. The write
//!   takes effect at its create; a racing lower write only adds a version
//!   that is already dominated.
//! - `get(k)` is [`Archive::hint`]: one LIST (strongly consistent) after the
//!   last value this process returned, so a read never returns less than an
//!   earlier read in the same process (**monotone read**), and every read
//!   returns at least every write that completed before it began.
//! - Each key is therefore a linearizable register whose only transition is
//!   upward, which is all `put_if` ever asks of it. No provider-version put
//!   is needed (R3: create-only puts stay in the P2 writer module).
//!
//! **Writer** (R6): keepers only. A member of a successor segment advances
//! the register once its segment holds a committed entry (J5), so the value
//! always names a witnessed segment; the order is `base`.
//!
//! **A hint is inert** (T2). Absent, stale or wrong costs walkers time: they
//! witness the named segment with its keepers and fall back to the root.
//! Versions below the value are unreachable and the collector deletes them.

use std::io;

use bytes::Bytes;
use journal_history::kernel::Genesis;
use journal_history::{Lsn, StreamId};

use super::names::{hint_name, hint_prefix, parse_hint};
use super::{Archive, invalid};

/// The register's value as this process last read it.
#[derive(Clone, Debug)]
pub(super) struct HintValue {
    pub(super) base: Lsn,
    pub(super) segment: StreamId,
    pub(super) genesis: Genesis,
}

/// The outcome of [`Archive::advance_hint`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HintWrite {
    /// The register now holds the segment (or a later one).
    Advanced,
    /// The register already held a segment at or above this base; nothing
    /// was written.
    Stale,
}

impl Archive {
    /// The register's value: the newest witnessed segment's genesis, or
    /// `None` if no successor of `log` was ever witnessed. Monotone per
    /// process.
    pub async fn hint(&self, log: StreamId) -> io::Result<Option<Genesis>> {
        Ok(self.hint_value(log).await?.map(|value| value.genesis))
    }

    /// The register's value with its name fields.
    pub(super) async fn hint_value(&self, log: StreamId) -> io::Result<Option<HintValue>> {
        let cached = self.state.lock().hints.get(&log).cloned();
        let prefix = hint_prefix(log);
        let keys = match &cached {
            Some(value) => {
                self.store
                    .list_after(&prefix, &hint_name(log, value.base, value.segment))
                    .await?
            }
            None => self.store.list(&prefix).await?,
        };
        // Ascending by name, so by `(base, seg)`: the value is the last valid.
        for key in keys.iter().rev() {
            let Some((base, segment)) = parse_hint(log, key) else {
                continue;
            };
            if let Some(genesis) = self.hint_version(log, base, segment).await? {
                let value = HintValue {
                    base,
                    segment,
                    genesis,
                };
                let mut state = self.state.lock();
                let entry = state.hints.entry(log).or_insert_with(|| value.clone());
                if (entry.base, entry.segment) < (value.base, value.segment) {
                    *entry = value;
                }
                return Ok(Some(entry.clone()));
            }
        }
        Ok(cached)
    }

    /// One version's genesis, if the object exists and is valid.
    async fn hint_version(&self, log: StreamId, base: Lsn, segment: StreamId) -> io::Result<Option<Genesis>> {
        let Some(bytes) = self.store.get(&hint_name(log, base, segment)).await? else {
            return Ok(None);
        };
        Ok(Genesis::decode(&bytes).ok().filter(|genesis| {
            genesis.base == base
                && genesis.prev.is_some()
                && genesis.log_id() == log
                && genesis.stream_id().ok() == Some(segment)
        }))
    }

    /// `put_if(hint, stored.base < segment.base, segment)`. Called by a
    /// keeper that is a member of `segment` once the segment holds a
    /// committed entry. Idempotent.
    pub async fn advance_hint(&self, log: StreamId, segment: &Genesis) -> io::Result<HintWrite> {
        if segment.prev.is_none() || segment.log_id() != log {
            return Err(invalid("hint segment is not a successor in this log"));
        }
        let id = segment
            .stream_id()
            .map_err(|_| invalid("unencodable genesis"))?;
        if let Some(value) = self.hint_value(log).await?
            && value.base >= segment.base
        {
            return Ok(HintWrite::Stale);
        }
        let bytes = segment.bytes().map_err(|_| invalid("unencodable genesis"))?;
        // `Exists` names the same bytes: the name commits to them.
        self.store
            .put_create_only(&hint_name(log, segment.base, id), Bytes::from(bytes))
            .await?;
        let value = HintValue {
            base: segment.base,
            segment: id,
            genesis: segment.clone(),
        };
        let mut state = self.state.lock();
        let entry = state.hints.entry(log).or_insert_with(|| value.clone());
        if (entry.base, entry.segment) < (value.base, value.segment) {
            *entry = value;
        }
        Ok(HintWrite::Advanced)
    }

    /// The register's segment if it starts above `end`
    /// (`ForgetFacts::hint_above`). The keeper still witnesses the named
    /// segment before relying on it.
    pub async fn hint_above(&self, log: StreamId, end: Lsn) -> io::Result<Option<(Lsn, StreamId)>> {
        Ok(self
            .hint_value(log)
            .await?
            .filter(|value| value.base > end)
            .map(|value| (value.base, value.segment)))
    }
}
