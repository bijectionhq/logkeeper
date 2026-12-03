//! The session's view of the archive and the region's anchors
//! (IMPLEMENTATION §2.6, §4.4): the root object (I2; read only, keepers
//! write it, §8.7), the hint register, the verified archive cut, the
//! verified-terminal walk, the AR5 hop check, the roster snapshot
//! pointers (SPEC §5.11) and the verified archive read below the keeper
//! floor (CONTRACT §6, O7).
//! Every object name, format and check lives in `crate::stream::archive` and
//! `journal_history::attest`; this is only the session's adapter onto
//! [`Archive`] and [`Verifier`] and the walker's [`HintSource`].

use std::{io, sync::Arc};

use bytes::Bytes;
use journal_contract::{BoxFuture, StreamId};
use journal_history::{Lsn, kernel::Genesis};
use parking_lot::Mutex;

use super::verify::{Hop, Verifier};
use crate::stream::{
    archive::{Archive, ObjectStore, VerifiedSnapshot, chosen_root},
    proposer::chain::{HintSource, HopCheck, Segment},
};

/// Archived terminals a verified-terminal walk follows at most.
const MAX_TERMINALS: usize = 4096;

/// Segment hops an archive read follows at most from its start.
const MAX_READ_HOPS: usize = 4096;

#[derive(Clone)]
pub(crate) struct ArchiveHints {
    archive: Option<Arc<Archive>>,
    verifier: Option<Arc<Verifier>>,
    /// The last segment an archive read verified, reused while a replay
    /// pages through it (verification reads every leaf from the base).
    snapshot: Arc<Mutex<Option<Arc<VerifiedSnapshot>>>>,
}

impl ArchiveHints {
    pub(crate) fn new(store: Option<Arc<dyn ObjectStore>>, verifier: Option<Arc<Verifier>>) -> Self {
        Self {
            archive: store.map(|store| Arc::new(Archive::reader(store))),
            verifier,
            snapshot: Arc::default(),
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.archive.is_some()
    }

    /// The positions the roster snapshot pointers of the journal log `log`
    /// claim, newest first; empty without an archive or on a store error
    /// (the fold then starts at position 1). Hints only.
    pub(crate) async fn snapshot_pointers(&self, log: StreamId) -> Vec<Lsn> {
        match &self.archive {
            Some(archive) => archive
                .snapshot_pointers(log, Lsn(0))
                .await
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }

    /// The verified archive cut over `segments` (newest first, as the
    /// session's cache yields them). `Lsn(0)` on any store error: the cut
    /// only ever rises, so a failed read costs freshness, not safety.
    pub(crate) async fn archived(&self, log: StreamId, segments: &[Segment]) -> Lsn {
        let Some(archive) = &self.archive else {
            return Lsn(0);
        };
        let ascending: Vec<Genesis> = segments
            .iter()
            .rev()
            .map(|segment| segment.genesis.clone())
            .collect();
        archive
            .archived_through(log, &ascending)
            .await
            .unwrap_or(Lsn(0))
    }

    /// CONTRACT §6: verified records `from..` (at most `max`) of `log` read
    /// from the archive, for a range below the keeper floor. `known` are the
    /// session's segments (newest first, all on the chain).
    ///
    /// The segment holding `from` is found from the newest known segment
    /// based below `from`, else from the log's root object (self-certifying:
    /// its digest is `log`), by following archived terminals verified under
    /// each segment's members (AR5, `extend_ok`; with anchors, the successor
    /// must also be anchored and bound, as in the verified-terminal walk).
    /// Its leaves verify as the archive cut does (content tag, link chain,
    /// Merkle root, a `Committed` certificate under its members), and each
    /// record must hash to its verified leaf. A page stops at that
    /// segment's verified end; the next read continues in the successor.
    ///
    /// `Ok(empty)`: the archive does not hold `from` (below its own floor,
    /// or past what it verified). `Err`: a store error.
    pub(crate) async fn read(
        &self,
        log: StreamId,
        known: &[Segment],
        from: Lsn,
        max: usize,
    ) -> io::Result<Vec<(Lsn, Bytes)>> {
        let Some(archive) = &self.archive else {
            return Ok(Vec::new());
        };
        if max == 0 {
            return Ok(Vec::new());
        }
        let cached = self.snapshot.lock().clone().filter(|snapshot| {
            snapshot.genesis().log_id() == log
                && snapshot.base() < from
                && from <= snapshot.through()
        });
        let snapshot = match cached {
            Some(snapshot) => snapshot,
            None => {
                let Some(genesis) = self.segment_holding(archive, log, known, from).await? else {
                    return Ok(Vec::new());
                };
                let snapshot = Arc::new(archive.verify_snapshot(log, &genesis).await?);
                *self.snapshot.lock() = Some(snapshot.clone());
                snapshot
            }
        };
        if from <= snapshot.base() || from > snapshot.through() {
            return Ok(Vec::new());
        }
        archive.read_records(log, &snapshot, from, max).await
    }

    /// The genesis of `log`'s segment whose range `(base, end]` holds `from`.
    async fn segment_holding(
        &self,
        archive: &Archive,
        log: StreamId,
        known: &[Segment],
        from: Lsn,
    ) -> io::Result<Option<Genesis>> {
        let start = known
            .iter()
            .find(|segment| segment.base() < from)
            .map(|segment| segment.genesis.clone());
        let mut genesis = match start {
            Some(genesis) => genesis,
            None => match archived_root(archive, log).await? {
                Some(root) => root,
                None => return Ok(None),
            },
        };
        for _ in 0..MAX_READ_HOPS {
            let Some(terminal) = archive.terminal(log, &genesis).await? else {
                // No archived terminal: `from` is here or not yet archived.
                return Ok(Some(genesis));
            };
            if from <= terminal.at() {
                return Ok(Some(genesis));
            }
            let Some(next) = terminal.next() else {
                // The log ended before `from`.
                return Ok(None);
            };
            if let Some(verifier) = &self.verifier
                && (!verifier.anchored(next) || verifier.bound(next).await != Some(true))
            {
                return Ok(None);
            }
            genesis = next.clone();
        }
        Ok(None)
    }

    /// AR5: from `s₀`, follow each archived terminal verified under its
    /// segment's members whose successor's journal is anchored and whose
    /// members are bound to that journal's roster.
    async fn terminal_walk(&self, log: StreamId) -> Option<Genesis> {
        let archive = self.archive.as_ref()?;
        let verifier = self.verifier.as_ref()?;
        let mut genesis = archived_root(archive, log).await.ok()??;
        if !verifier.anchored(&genesis) {
            return None;
        }
        for _ in 0..MAX_TERMINALS {
            let Some(terminal) = archive.terminal(log, &genesis).await.ok()? else {
                // Not archived yet: the segment is still at its keepers.
                return Some(genesis);
            };
            let Some(next) = terminal.next() else {
                // The log's End: the ended segment answers the walk.
                return Some(genesis);
            };
            if !verifier.anchored(next) || verifier.bound(next).await != Some(true) {
                return None;
            }
            genesis = next.clone();
        }
        None
    }
}

/// I2 with I7 for walks over the archive alone: `chosen_root`, where an
/// attempt counts as committed when the archive holds its terminal,
/// verified under its members (only a committed segment certifies one).
/// When no attempt has an archived terminal, the log's committed first
/// segment (if any) is still at its keepers: take the highest attempt, which
/// the walk then reads from its keepers.
async fn archived_root(archive: &Archive, log: StreamId) -> io::Result<Option<Genesis>> {
    let roots = archive.roots(log).await?;
    let mut attempts = Vec::with_capacity(roots.len());
    for (attempt, genesis) in &roots {
        attempts.push((*attempt, archive.terminal(log, genesis).await?.is_some()));
    }
    let chosen = chosen_root(attempts).or_else(|| roots.first().map(|(attempt, _)| *attempt));
    Ok(roots
        .into_iter()
        .find(|(attempt, _)| Some(*attempt) == chosen)
        .map(|(_, genesis)| genesis)
        .filter(|genesis| genesis.prev.is_none() && genesis.log_id() == log))
}

impl HintSource for ArchiveHints {
    fn hints(&self, log: StreamId) -> BoxFuture<'_, Vec<Genesis>> {
        Box::pin(async move {
            let Some(archive) = &self.archive else {
                return Vec::new();
            };
            // The register holds the newest witnessed successor (P4).
            archive.hint(log).await.ok().flatten().into_iter().collect()
        })
    }

    fn roots(&self, log: StreamId) -> BoxFuture<'_, Vec<Genesis>> {
        Box::pin(async move {
            let Some(archive) = &self.archive else {
                return Vec::new();
            };
            archive
                .roots(log)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|(_, genesis)| genesis)
                .collect()
        })
    }

    fn located(&self, log: StreamId) -> BoxFuture<'_, Option<Genesis>> {
        Box::pin(self.terminal_walk(log))
    }

    fn hop<'a>(&'a self, pred: &'a Segment, next: &'a Genesis) -> BoxFuture<'a, HopCheck> {
        Box::pin(async move {
            let Some(verifier) = &self.verifier else {
                return HopCheck::Take;
            };
            match verifier.hop(&pred.genesis, pred.id, next).await {
                Hop::Verified | Hop::Uncertified => HopCheck::Take,
                Hop::Invalid => HopCheck::Refuse,
            }
        })
    }
}
