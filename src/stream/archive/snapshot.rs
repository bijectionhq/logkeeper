//! Roster snapshot pointers (SPEC §5.11; `docs/endgame/IMPLEMENTATION.md`
//! §8.6).
//!
//! The roster class appends a `Snapshot` record (the whole active roster)
//! to its journal's own log, then creates `snapshot/<at>` under that log's
//! archive prefix. A session folding the roster cold starts at the newest
//! pointer instead of position 1.
//!
//! A pointer decides nothing. Its name is a claim that position `at` holds
//! a `Snapshot`; the reader reads that record from the log's verified chain
//! and uses it only if it decodes as one. A lying, stale or squatted pointer
//! costs one read and the reader falls back to an older pointer, then to
//! position 1. An older true pointer is still correct: every `Snapshot`
//! restates the roster in force where it stands.
//!
//! Pointers are create-only and empty, so a duplicate write by a second
//! reconciler replica is harmless (R9). They stay until the log's archive
//! is disposed; there is one per `snapshot_every` roster records.

use std::io;

use bytes::Bytes;
use journal_history::{Lsn, StreamId};

use super::Archive;
use super::names::{parse_snapshot, snapshot_name, snapshot_prefix};

impl Archive {
    /// Claims that the journal log `log` holds a roster `Snapshot` record at
    /// `at`. Create-only and idempotent.
    pub async fn point_snapshot(&self, log: StreamId, at: Lsn) -> io::Result<()> {
        self.store
            .put_create_only(&snapshot_name(log, at), Bytes::new())
            .await
            .map(drop)
    }

    /// The positions the snapshot pointers of `log` claim above `after`,
    /// newest first. One LIST. Hints only: the caller reads each record.
    pub async fn snapshot_pointers(&self, log: StreamId, after: Lsn) -> io::Result<Vec<Lsn>> {
        let mut found: Vec<Lsn> = self
            .store
            .list_after(&snapshot_prefix(log), &snapshot_name(log, after))
            .await?
            .iter()
            .filter_map(|key| parse_snapshot(log, key))
            .filter(|at| *at > after)
            .collect();
        found.sort_unstable_by(|a, b| b.cmp(a));
        Ok(found)
    }
}
