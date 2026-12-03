//! The session's view of the archive and the region's anchors
//! (IMPLEMENTATION §2.6, §4.4): the root object (I2), the hint register, the
//! verified archive cut, the verified-terminal walk, the AR5 hop check and
//! the roster snapshot pointers (SPEC §5.11).
//! Every object name, format and check lives in `crate::stream::archive` and
//! `journal_history::attest`; this is only the session's adapter onto
//! [`Archive`] and [`Verifier`] and the walker's [`HintSource`].

use std::{io, sync::Arc};

use journal_contract::{BoxFuture, StreamId};
use journal_history::{Lsn, kernel::Genesis};

use super::verify::{Hop, Verifier};
use crate::stream::{
    archive::{Archive, ObjectStore},
    proposer::chain::{HintSource, HopCheck, Segment},
};

/// Archived terminals a verified-terminal walk follows at most.
const MAX_TERMINALS: usize = 4096;

#[derive(Clone)]
pub(crate) struct ArchiveHints {
    archive: Option<Arc<Archive>>,
    verifier: Option<Arc<Verifier>>,
}

impl ArchiveHints {
    pub(crate) fn new(store: Option<Arc<dyn ObjectStore>>, verifier: Option<Arc<Verifier>>) -> Self {
        Self {
            archive: store.map(|store| Arc::new(Archive::reader(store))),
            verifier,
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.archive.is_some()
    }

    /// The newest root attempt of `log`, if any (I7: attempts stay dense).
    pub(crate) async fn root_attempt(&self, log: StreamId) -> io::Result<Option<u32>> {
        match &self.archive {
            Some(archive) => Ok(archive.latest_root(log).await?.map(|(attempt, _)| attempt)),
            None => Ok(None),
        }
    }

    /// I2: create `archive/<log>/root/<attempt>` with `s0` create-only, or
    /// adopt the genesis another creator placed first. Without an archive
    /// the caller's `s0` stands.
    pub(crate) async fn create_root(
        &self,
        log: StreamId,
        attempt: u32,
        s0: &Genesis,
    ) -> io::Result<Genesis> {
        match &self.archive {
            Some(archive) => archive.create_root(log, attempt, s0).await,
            None => Ok(s0.clone()),
        }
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

    /// AR5: from `s₀`, follow each archived terminal verified under its
    /// segment's members whose successor's journal is anchored and whose
    /// members are bound to that journal's roster.
    async fn terminal_walk(&self, log: StreamId) -> Option<Genesis> {
        let archive = self.archive.as_ref()?;
        let verifier = self.verifier.as_ref()?;
        let (_, mut genesis) = archive.latest_root(log).await.ok()??;
        if genesis.prev.is_some() || genesis.log_id() != log || !verifier.anchored(&genesis) {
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

    fn root(&self, log: StreamId) -> BoxFuture<'_, Option<Genesis>> {
        Box::pin(async move {
            let (_, genesis) = self.archive.as_ref()?.latest_root(log).await.ok()??;
            Some(genesis)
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
