//! The root object (I2) and per-segment hint objects (J5, CS-F3).
//!
//! Both are create-only, so no delayed `PUT` can regress a hint and no
//! writer can overwrite one. A hint is EA2-style: absent, stale or wrong
//! costs only time, because the walker witnesses every start with keepers
//! (annex 2 §2.5).

use std::io;

use bytes::Bytes;
use journal_history::kernel::Genesis;
use journal_history::{Lsn, StreamId};

use super::names::{hint_name, hints_prefix, parse_hint, root_name};
use super::store::Put;
use super::{Archive, invalid};

impl Archive {
    /// Decides the log's first segment (I2): creates `root` holding `s0`'s
    /// genesis, or returns the genesis an earlier creator stored. The caller
    /// joins the returned genesis.
    pub async fn create_root(&self, log: StreamId, s0: &Genesis) -> io::Result<Genesis> {
        if s0.prev.is_some() || s0.log_id() != log {
            return Err(invalid("root genesis is not this log's first segment"));
        }
        let bytes = s0.bytes().map_err(|_| invalid("unencodable genesis"))?;
        match self
            .store
            .put_create_only(&root_name(log), Bytes::from(bytes))
            .await?
        {
            Put::Created => Ok(s0.clone()),
            Put::Exists => self
                .root(log)
                .await?
                .ok_or_else(|| invalid("root object vanished")),
        }
    }

    /// The log's first segment, if `create` decided it. The genesis must be a
    /// first segment of `log`; its members are bound only by the bucket policy
    /// (create-only, writable by nodes and keepers), so callers witness it.
    pub async fn root(&self, log: StreamId) -> io::Result<Option<Genesis>> {
        let Some(bytes) = self.store.get(&root_name(log)).await? else {
            return Ok(None);
        };
        let genesis = Genesis::decode(&bytes).map_err(|_| invalid("malformed root object"))?;
        if genesis.prev.is_some() || genesis.log_id() != log {
            return Err(invalid("root object names another log"));
        }
        Ok(Some(genesis))
    }

    /// Creates `segment`'s hint: `hints/<base>-<seg>` holding its genesis.
    /// Done by a member of `segment` once it holds a committed entry, so
    /// every hint names a witnessed segment. Idempotent.
    pub async fn create_hint(&self, log: StreamId, segment: &Genesis) -> io::Result<()> {
        if segment.prev.is_none() || segment.log_id() != log {
            return Err(invalid("hint segment is not a successor in this log"));
        }
        let bytes = segment.bytes().map_err(|_| invalid("unencodable genesis"))?;
        let id = segment
            .stream_id()
            .map_err(|_| invalid("unencodable genesis"))?;
        self.store
            .put_create_only(&hint_name(log, segment.base, id), Bytes::from(bytes))
            .await?;
        Ok(())
    }

    /// Hint names in descending base: `(base, segment)`. Cheap: one LIST.
    pub async fn hint_names(&self, log: StreamId) -> io::Result<Vec<(Lsn, StreamId)>> {
        let mut names: Vec<_> = self
            .store
            .list(&hints_prefix(log))
            .await?
            .iter()
            .filter_map(|key| parse_hint(log, key))
            .collect();
        names.sort_by(|a, b| b.cmp(a));
        Ok(names)
    }

    /// One hint's genesis, if the object exists and is self-consistent: its
    /// genesis digests to `segment`, belongs to `log` and starts at `base`.
    pub async fn hint(
        &self,
        log: StreamId,
        base: Lsn,
        segment: StreamId,
    ) -> io::Result<Option<Genesis>> {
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

    /// Every self-consistent hint in descending base (the walker's order).
    /// Malformed objects are skipped: a squatter only costs time.
    pub async fn hints(&self, log: StreamId) -> io::Result<Vec<(Lsn, Genesis)>> {
        let mut out = Vec::new();
        for (base, segment) in self.hint_names(log).await? {
            if let Some(genesis) = self.hint(log, base, segment).await? {
                out.push((base, genesis));
            }
        }
        Ok(out)
    }

    /// The newest hint with `base > end`, for `ForgetFacts::hint_above`. The
    /// keeper still witnesses the named segment before relying on it.
    pub async fn hint_above(
        &self,
        log: StreamId,
        end: Lsn,
    ) -> io::Result<Option<(Lsn, StreamId)>> {
        for (base, segment) in self.hint_names(log).await? {
            if base <= end {
                return Ok(None);
            }
            if self.hint(log, base, segment).await?.is_some() {
                return Ok(Some((base, segment)));
            }
        }
        Ok(None)
    }
}
