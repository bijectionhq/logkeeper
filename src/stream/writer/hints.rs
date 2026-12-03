//! The session's view of the archive (IMPLEMENTATION §2.6, §4.4): the root
//! object (I2), witnessed-segment hints and the verified archive cut. Every
//! object name, format and check lives in `crate::stream::archive`; this is
//! only the session's adapter onto [`Archive`] and the walker's
//! [`HintSource`].

use std::{io, sync::Arc};

use journal_contract::{BoxFuture, StreamId};
use journal_history::{Lsn, kernel::Genesis};

use crate::stream::{
    archive::{Archive, ObjectStore},
    proposer::chain::{HintSource, Segment},
};

/// Hint objects read per walk, newest first.
const HINTS_READ: usize = 8;

#[derive(Clone)]
pub(crate) struct ArchiveHints {
    archive: Option<Arc<Archive>>,
}

impl ArchiveHints {
    pub(crate) fn new(store: Option<Arc<dyn ObjectStore>>) -> Self {
        Self {
            archive: store.map(|store| Arc::new(Archive::reader(store))),
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.archive.is_some()
    }

    /// I2: create `archive/<log>/root` with `s0` create-only, or adopt the
    /// genesis another creator placed first. Without an archive the caller's
    /// `s0` stands.
    pub(crate) async fn create_root(&self, log: StreamId, s0: &Genesis) -> io::Result<Genesis> {
        match &self.archive {
            Some(archive) => archive.create_root(log, s0).await,
            None => Ok(s0.clone()),
        }
    }

    /// Record a witnessed successor: `archive/<log>/hints/<base>-<seg>`.
    /// Policy only; a failure delays forgetting. First segments have no hint
    /// (the root object names them).
    pub(crate) async fn create_hint(&self, log: StreamId, segment: &Segment) -> io::Result<()> {
        match &self.archive {
            Some(archive) if segment.genesis.prev.is_some() => {
                archive.create_hint(log, &segment.genesis).await
            }
            _ => Ok(()),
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
}

impl HintSource for ArchiveHints {
    fn hints(&self, log: StreamId) -> BoxFuture<'_, Vec<Genesis>> {
        Box::pin(async move {
            let Some(archive) = &self.archive else {
                return Vec::new();
            };
            let Ok(names) = archive.hint_names(log).await else {
                return Vec::new();
            };
            let mut hints = Vec::new();
            for (base, segment) in names.into_iter().take(HINTS_READ) {
                if let Ok(Some(genesis)) = archive.hint(log, base, segment).await {
                    hints.push(genesis);
                }
            }
            hints
        })
    }

    fn root(&self, log: StreamId) -> BoxFuture<'_, Option<Genesis>> {
        Box::pin(async move { self.archive.as_ref()?.root(log).await.ok()? })
    }
}
