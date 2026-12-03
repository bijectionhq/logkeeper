//! The in-keeper archive driver: uploads committed slices through the
//! archive (lane C), then gathers the facts for forgetting by itself and
//! asks the kernel to admit `forget_leaves` and `forget_segment`
//! (annex 2 §2.7, README §B.4, IMPLEMENTATION I8).
//!
//! Nothing here is trusted by the kernel beyond `ForgetFacts`, and every
//! fact comes from this keeper's own observations: its byte-compared
//! archive confirmations, `Observe` replies from the successor's or
//! predecessor's keepers, and a `LIST` of the log's hint objects.

use std::{collections::HashMap, io, sync::Arc, time::Duration};

use journal_history::{
    LinkIndex, Lsn, StreamId,
    kernel::{
        ForgetFacts, Genesis, Link, LinkKind, Maintenance,
        authority::{on_chain, orphaned},
    },
};
use tokio_util::sync::CancellationToken;

use crate::stream::{
    archive::Archive,
    keeper::{
        engine::{CommittedView, KernelKeeper, SegmentSource},
        kernel::KReply,
    },
    kwire::{KRequest, Reply, Request, Transport},
};

/// How the driver paces itself.
#[derive(Clone, Copy, Debug)]
pub struct ArchiveDriver {
    /// Time between upload and forget passes.
    pub period: Duration,
    /// Time to wait for one peer reply while gathering facts.
    pub peer_timeout: Duration,
}

impl Default for ArchiveDriver {
    fn default() -> Self {
        Self {
            period: Duration::from_secs(5),
            peer_timeout: Duration::from_secs(2),
        }
    }
}

impl ArchiveDriver {
    /// Run until `stop`: a pass every `period`, and an immediate check of any
    /// segment a `Forget` request scheduled.
    pub async fn run(
        self,
        keeper: KernelKeeper,
        archive: Arc<Archive>,
        peers: Arc<dyn Transport>,
        stop: CancellationToken,
    ) -> io::Result<()> {
        let mut ticker = tokio::time::interval(self.period);
        loop {
            tokio::select! {
                () = stop.cancelled() => return Ok(()),
                _ = ticker.tick() => {
                    // An archive outage costs disk, never write availability.
                    let _ = self.pass(&keeper, &archive, &*peers, None).await;
                }
                Some(stream) = keeper.next_scheduled_forget() => {
                    let _ = self.pass(&keeper, &archive, &*peers, Some(stream)).await;
                }
            }
        }
    }

    /// Upload what is due, then try to forget, over `only` or every segment.
    async fn pass(
        &self,
        keeper: &KernelKeeper,
        archive: &Archive,
        peers: &dyn Transport,
        only: Option<StreamId>,
    ) -> io::Result<()> {
        let source = keeper.source().await.map_err(transport)?;
        let hosted = source.streams();
        let confirmed: HashMap<StreamId, Lsn> = archive
            .run_uploads(&source, &hosted)
            .await?
            .into_iter()
            .collect();
        let streams = match only {
            Some(stream) => vec![stream],
            None => hosted,
        };
        for stream in streams {
            let Some(view) = source.committed(stream) else {
                continue;
            };
            let archived = match confirmed.get(&stream) {
                Some(cut) => *cut,
                None => archive.confirmed(stream).await,
            };
            // Retention and disposal (lane C collector): trimmed `records`
            // slices past `H_arch`, dominated hint versions, and the whole
            // log once a matured `End{dispose: true}` grant allows it.
            // Idempotent across members; a failure only keeps bytes longer.
            let _ = archive.collect(&view).await;
            let facts = self.facts(archive, peers, stream, &view, archived).await;
            // Leaves first: everything trimmed and confirmed.
            let through = Lsn(archived.0.min(view.floor.0.saturating_sub(1)));
            if through > view.forgotten {
                keeper
                    .apply_maintenance(Maintenance::ForgetLeaves { stream, through }, facts)
                    .await
                    .map_err(transport)?;
            }
            if view.terminal.is_some() || facts.orphaned {
                let reply = keeper
                    .apply_maintenance(Maintenance::ForgetSegment { stream }, facts)
                    .await
                    .map_err(transport)?;
                if matches!(reply, Reply::Forgot { segment: true, .. }) {
                    archive.forget(stream);
                }
            }
        }
        Ok(())
    }

    /// Gather `ForgetFacts` for one segment. A fact that cannot be
    /// established is `false`: forgetting waits.
    async fn facts(
        &self,
        archive: &Archive,
        peers: &dyn Transport,
        stream: StreamId,
        view: &CommittedView,
        archived: Lsn,
    ) -> ForgetFacts {
        let log = view.genesis.log_id();
        let end = view.end();
        let archived_terminal =
            end.is_some_and(|end| archived >= end) && archive.archived_terminal(stream);
        let successor_on_chain = match view.terminal.as_ref().map(|link| &link.kind) {
            Some(LinkKind::Extend { next }) => self.successor_on_chain(peers, next).await,
            _ => false,
        };
        // One LIST plus one GET: the newest self-consistent hint above the
        // end. A hint only shortens walks; the walker witnesses it.
        let hint_above = match end {
            Some(end) => archive
                .hint_above(log, end)
                .await
                .is_ok_and(|hint| hint.is_some()),
            None => false,
        };
        let orphaned = self.orphaned(peers, stream, view).await;
        let disposed = archive.disposed(log);
        ForgetFacts {
            archived,
            archived_terminal,
            successor_on_chain,
            hint_above,
            orphaned,
            disposed,
        }
    }

    /// `on_chain(next)`: some member of `next` shows an accepted entry.
    async fn successor_on_chain(&self, peers: &dyn Transport, next: &Genesis) -> bool {
        let Ok(id) = next.stream_id() else {
            return false;
        };
        let mut lens = Vec::new();
        for (member, _) in &next.members {
            if let Some((len, _, _)) = self.observe(peers, member.keeper, id).await {
                lens.push(len);
            }
        }
        on_chain(next, &lens)
    }

    /// `orphaned(pred, s)` over the predecessor's committed links, as one of
    /// its keepers reports them. Committed links are the same on every
    /// keeper, so one answer suffices.
    async fn orphaned(&self, peers: &dyn Transport, stream: StreamId, view: &CommittedView) -> bool {
        let Some(prev) = &view.genesis.prev else {
            return false;
        };
        for (member, _) in &prev.ensemble {
            if let Some((_, links, committed)) = self.observe(peers, member.keeper, prev.stream).await
            {
                let committed = &links[..(committed as usize).min(links.len())];
                return orphaned(committed, &view.genesis, stream);
            }
        }
        false
    }

    /// One read-only `Observe` from the start of a segment's links.
    async fn observe(
        &self,
        peers: &dyn Transport,
        keeper: journal_history::KeeperId,
        stream: StreamId,
    ) -> Option<(u64, Vec<Link>, u64)> {
        let request = Request::kernel(
            stream,
            KRequest::Observe {
                b: None,
                after_link: LinkIndex(0),
            },
        );
        let reply = tokio::time::timeout(self.peer_timeout, peers.call(keeper, request))
            .await
            .ok()?
            .ok()?;
        match reply {
            Reply::Kernel {
                kernel:
                    KReply::Observed {
                        len,
                        links,
                        committed_links,
                        ..
                    },
                ..
            } => Some((len, links, committed_links)),
            _ => None,
        }
    }
}

fn transport(error: crate::stream::kwire::TransportError) -> io::Error {
    io::Error::other(format!("keeper unreachable: {error:?}"))
}
