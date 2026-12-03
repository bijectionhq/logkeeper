//! The root object: one first segment per log, decided create-only (I2),
//! with a successor rule for an `s₀` whose members answer `Expired` (I7).
//!
//! **Writers.** Keepers write the root, never callers (IMPLEMENTATION
//! §8.7). A keeper answering `Request::Create` (the `Join` of a first
//! segment) decides the root through its own archive store with
//! [`Archive::decide_root`] before it joins. Every member of one `s₀` writes
//! the same bytes, so losing that race is harmless: the object is
//! content-checked, and a member that finds another genesis answers
//! `Rooted` instead of joining. Nodes need no write on the bucket.
//!
//! **Attempts.** The root is a dense sequence of create-only objects
//! `root/<attempt>`, each holding one `s₀` genesis of the log. Attempt `0` is
//! the first placement any creator sent. The first `PUT` of an attempt
//! decides that attempt's `s₀`; a creator that loses the race joins the
//! winner's genesis, which the keepers hand back (`Rooted`).
//!
//! **Successor rule.** A keeper writes attempt `a + 1` only for a creator
//! that names attempt `a`'s segment in `supersedes`, which it does only
//! after a majority of attempt `a`'s members answered `Join` with `Expired`
//! ([`successor_attempt`](super::plan::successor_attempt)). `Expired` means
//! the keeper's create floor is above the genesis's `roster_at`; create
//! floors only rise, so that majority never joins, and attempt `a` can never
//! commit an entry. Hence at most one attempt of a log is ever committed
//! (joined by a majority), and it is the highest committed one. As before,
//! the keepers trust the creator's `Expired` claim, which only an admitted
//! creator (`Genesis::admits_create`) can make.
//!
//! **Walkers** list the attempts in descending order and start from the
//! highest attempt whose genesis a majority observes
//! ([`chosen_root`](super::plan::chosen_root)). An attempt above it that no
//! majority joined is a creator that crashed between its `PUT` and its
//! joins; the next `create` joins it.
//!
//! Every attempt stays until the log is disposed: lower attempts are tiny,
//! bounded by the number of re-placements, and deleting one would need
//! keeper evidence the collector does not have.

use std::io;

use bytes::Bytes;
use journal_history::StreamId;
use journal_history::kernel::Genesis;

use super::names::{parse_root, root_name, root_prefix};
use super::store::Put;
use super::{Archive, invalid};

impl Archive {
    /// Decides attempt `attempt` of the log's first segment: creates
    /// `root/<attempt>` holding `s0`, or returns the genesis another keeper
    /// stored there first. Used by [`Archive::decide_root`].
    ///
    /// Attempt `a > 0` is refused unless `root/<a - 1>` exists, so attempts
    /// stay dense. The creator has seen a majority of attempt `a - 1`'s
    /// members answer `Expired` (I7).
    pub async fn create_root(&self, log: StreamId, attempt: u32, s0: &Genesis) -> io::Result<Genesis> {
        if s0.prev.is_some() || s0.log_id() != log {
            return Err(invalid("root genesis is not this log's first segment"));
        }
        if let Some(prior) = attempt.checked_sub(1)
            && self.store.get(&root_name(log, prior)).await?.is_none()
        {
            return Err(invalid("root attempt skips its predecessor"));
        }
        let bytes = s0.bytes().map_err(|_| invalid("unencodable genesis"))?;
        match self
            .store
            .put_create_only(&root_name(log, attempt), Bytes::from(bytes))
            .await?
        {
            Put::Created => Ok(s0.clone()),
            Put::Exists => self
                .root_attempt(log, attempt)
                .await?
                .ok_or_else(|| invalid("root attempt is unreadable")),
        }
    }

    /// The keeper's root decision for a `Create` of `s0` (module docs):
    /// returns the genesis the root names once this call is done. The
    /// keeper joins `s0` only if that is `s0`; otherwise it answers
    /// `Rooted` with the returned genesis.
    ///
    /// - No attempt yet: create attempt `0` with `s0`.
    /// - The latest attempt holds `s0`: nothing to write.
    /// - The latest attempt holds another genesis whose segment id is
    ///   `supersedes`: create the next attempt with `s0`.
    /// - Otherwise: the latest attempt's genesis.
    ///
    /// Every write is create-only and content-checked, so members of one
    /// `s0` racing each other all get `s0` back.
    pub async fn decide_root(
        &self,
        log: StreamId,
        s0: &Genesis,
        supersedes: Option<StreamId>,
    ) -> io::Result<Genesis> {
        if s0.prev.is_some() || s0.base.0 != 0 || s0.log_id() != log {
            return Err(invalid("root genesis is not this log's first segment"));
        }
        let attempt = match self.latest_root(log).await? {
            None => 0,
            Some((_, latest)) if latest == *s0 => return Ok(latest),
            Some((attempt, latest)) => {
                let superseded = supersedes
                    .is_some_and(|segment| latest.stream_id().ok() == Some(segment));
                if !superseded {
                    return Ok(latest);
                }
                attempt
                    .checked_add(1)
                    .ok_or_else(|| invalid("root attempts exhausted"))?
            }
        };
        self.create_root(log, attempt, s0).await
    }

    /// One root attempt's genesis, if the object exists and holds a first
    /// segment of `log`. Its members are bound only by the bucket policy
    /// (create-only, writable by keepers only), so callers witness it.
    pub async fn root_attempt(&self, log: StreamId, attempt: u32) -> io::Result<Option<Genesis>> {
        let Some(bytes) = self.store.get(&root_name(log, attempt)).await? else {
            return Ok(None);
        };
        Ok(Genesis::decode(&bytes)
            .ok()
            .filter(|genesis| genesis.prev.is_none() && genesis.log_id() == log))
    }

    /// Root attempt numbers in descending order. One LIST.
    pub async fn root_attempts(&self, log: StreamId) -> io::Result<Vec<u32>> {
        let mut attempts: Vec<u32> = self
            .store
            .list(&root_prefix(log))
            .await?
            .iter()
            .filter_map(|key| parse_root(log, key))
            .collect();
        attempts.sort_unstable_by(|a, b| b.cmp(a));
        Ok(attempts)
    }

    /// Every readable root attempt, highest first: the walker witnesses them
    /// in this order and starts from the first a majority observes.
    pub async fn roots(&self, log: StreamId) -> io::Result<Vec<(u32, Genesis)>> {
        let mut out = Vec::new();
        for attempt in self.root_attempts(log).await? {
            if let Some(genesis) = self.root_attempt(log, attempt).await? {
                out.push((attempt, genesis));
            }
        }
        Ok(out)
    }

    /// The highest root attempt, committed or not: where a creator starts.
    /// `create` is idempotent, so a creator first joins the latest attempt's
    /// genesis, and moves on only on a majority of `Expired`.
    pub async fn latest_root(&self, log: StreamId) -> io::Result<Option<(u32, Genesis)>> {
        for attempt in self.root_attempts(log).await? {
            if let Some(genesis) = self.root_attempt(log, attempt).await? {
                return Ok(Some((attempt, genesis)));
            }
        }
        Ok(None)
    }
}
