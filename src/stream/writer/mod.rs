//! Writer-driven stream journal over an authenticated keeper transport.

mod append;
mod authority;
mod batch;
mod certify;
mod clock;
pub(super) mod decision;
mod head;
mod grants;
pub use grants::{GrantCut, GrantOutcome};
mod history;
mod opening;
mod read;
mod reconfigure;
mod recovery;
mod timed;

pub use reconfigure::{Reconfiguration, Reconfigurations, WriterStats};

pub use super::timed::TimedOriginal;

use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::Duration,
};

use bytes::Bytes;
use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::{
    BoxFuture, Epoch, Genesis, Identity, Journal, JournalError, Lsn, MAX_APPEND_RECORDS, Page,
    Result, StreamId,
};
use journal_history::{Anchor, Chain, LinkKind};
use parking_lot::Mutex;
use tokio::sync::{Mutex as AsyncMutex, oneshot};

use self::{
    append::Active,
    authority::{SharedJournal, VerifiedJournal},
    certify::{CERTIFY_INTERVAL, Certifying},
    decision::QUORUM,
    recovery::{Chosen, Recovery},
};
use super::{
    proposer::{
        driver, map_refusal,
        mutation::{Kind, Mutation},
        refusal,
    },
    timed::Entry,
    wire::{KeeperId, LinkIndex, ReplayBookmark, Reply, Request, Transport},
};

/// A single retained-floor decision and the published prefix that covers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObservedHead {
    pub through: Lsn,
    pub first_retained: Lsn,
    pub bookmark: Option<Lsn>,
    pub replay: Option<ReplayBookmark>,
    pub retained_bytes: Option<u64>,
}

/// A quorum-certified historical cut and an observed retention view for replay.
/// The promise is an election hint. This result grants no writer authority.
#[derive(Clone, Debug)]
pub struct HistoricalPublishedCut {
    pub proof: journal_history::Cut,
    pub prefix: ObservedHead,
    pub highest_observed_promise: Option<Epoch>,
}

/// Optional admission policy for seal. By default any authenticated identity can seal.
pub trait SealPolicy: Send + Sync {
    fn authorize(&self, stream: StreamId, epoch: Epoch, identity: &Identity) -> Result<()>;
}

#[derive(Clone)]
pub struct Writer {
    io: Arc<Io>,
    /// The keepers known from the journal URL. The roster comes from the journal chain.
    keepers: Arc<[KeeperId]>,
    anchor: Arc<Anchor>,
    journal: SharedJournal,
    streams: Arc<Mutex<HashMap<StreamId, Arc<Stream>>>>,
    grant_proposers: Arc<std::sync::atomic::AtomicU64>,
    seal_policy: Option<Arc<dyn SealPolicy>>,
    timed_authority: Option<Arc<timed::Authority>>,
    /// A shared gate for optional copies across this writer's streams.
    rebalancing: Arc<AsyncMutex<()>>,
    /// Reconfiguration counters and the outcome of each stream's last one.
    stats: Arc<reconfigure::Stats>,
}

#[derive(Clone, Copy)]
enum SealIntent {
    Legacy,
    Managed,
    Settle,
    Close(CloseSelection),
}

#[derive(Clone, Copy)]
struct CloseSelection {
    at: Option<(Lsn, Lsn)>,
    destination: Option<journal_history::Digest>,
}

impl CloseSelection {
    fn matches(self, head: Lsn, floor: Lsn) -> bool {
        self.at.is_none_or(|at| at == (head, floor))
    }

    fn check(self, head: Lsn, floor: Lsn, closed: bool, destination: Option<journal_history::Digest>) -> Result<()> {
        if closed && self.matches(head, floor) && self.destination.is_none_or(|expected| destination == Some(expected)) {
            Ok(())
        } else {
            Err(JournalError::Conflict { head })
        }
    }
}

struct Io {
    /// Piggybacks certificates and gathers shares on every stream request.
    transport: Arc<Certifying>,
    proposal: u128,
    /// Most pending records one lane sends in a single keeper append.
    append_records: usize,
    /// How long a member's lane may stay unresponsive with entries to take
    /// before the writer replaces the member.
    lane_timeout: Duration,
}

type Heads = Vec<oneshot::Sender<Result<Lsn>>>;

/// Most bytes in one `append` batch of several records, matching a keeper's
/// per-stream round budget.
const MAX_APPEND_BYTES: usize = 4 * 1024 * 1024;

/// Moves one call follows, enough for a second reconfiguration during the call.
const MOVES: usize = 3;

struct Stream {
    id: StreamId,
    /// The ensemble governing the next entry. A reconfiguration this writer
    /// commits changes it in place.
    ensemble: Mutex<[KeeperId; 3]>,
    /// The verified chain, when some keeper served it or this writer created
    /// the stream.
    chain: Option<Chain>,
    /// The newest committed link this writer knows: its seals carry it.
    chain_head: std::sync::atomic::AtomicU64,
    /// The committed links from link 1, as far as this writer holds them
    /// contiguously. A seal adopts them without asking a keeper again.
    links: Mutex<Vec<journal_history::Link>>,
    mutation: AsyncMutex<Option<Recovery>>,
    opening: OnceLock<AsyncMutex<()>>,
    active: Mutex<Option<Arc<Active>>>,
    heads: Mutex<Heads>,
}

impl Writer {
    /// `keepers` are the authenticated keeper IDs in `journal_url` order. The
    /// transport authenticates the writer identity, and `anchor` is the
    /// journal's trust anchor: every roster, genesis and chain the writer acts
    /// on is verified against it. Clone the writer to share its per-stream state.
    pub fn new(
        transport: Arc<dyn Transport>,
        keepers: impl IntoIterator<Item = KeeperId>,
        anchor: Anchor,
    ) -> Result<Self> {
        Self::new_with_proposal(transport, keepers, anchor, uuid::Uuid::new_v4().as_u128())
    }

    pub(crate) fn new_with_proposal(
        transport: Arc<dyn Transport>,
        keepers: impl IntoIterator<Item = KeeperId>,
        anchor: Anchor,
        proposal: u128,
    ) -> Result<Self> {
        let keepers: Arc<[KeeperId]> = keepers.into_iter().collect();
        if keepers.len() < 3
            || keepers
                .iter()
                .enumerate()
                .any(|(i, id)| keepers[..i].contains(id))
        {
            return Err(JournalError::Unavailable);
        }
        Ok(Self {
            io: Arc::new(Io {
                transport: Arc::new(Certifying::new(transport, CERTIFY_INTERVAL)),
                proposal,
                append_records: append::APPEND_RECORDS,
                lane_timeout: reconfigure::LANE_TIMEOUT,
            }),
            keepers,
            journal: Arc::new(Mutex::new(VerifiedJournal::new(&anchor))),
            anchor: Arc::new(anchor),
            streams: Arc::default(),
            grant_proposers: Arc::default(),
            seal_policy: None,
            timed_authority: None,
            rebalancing: Arc::default(),
            stats: Arc::default(),
        })
    }

    /// Opens a distinct proposer on the same transport and journal anchor.
    /// A hosted residence uses this when it must own a separate writer grant.
    pub fn new_proposer(&self) -> Result<Self> {
        use sha2::{Digest, Sha256};
        use std::sync::atomic::Ordering;

        let sequence = self.grant_proposers.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_add(1)
        }).map_err(|_| JournalError::Unavailable)?;
        let mut nonce = Sha256::new();
        nonce.update(b"logkeeper/child-proposer\0");
        nonce.update(self.io.proposal.to_be_bytes());
        nonce.update(sequence.to_be_bytes());
        let digest = nonce.finalize();
        let proposal = u128::from_be_bytes(digest[..16].try_into().expect("a 16-byte digest prefix"));
        let mut writer = Self::new_with_proposal(
            self.io.transport.inner().clone(), self.keepers.iter().copied(), (*self.anchor).clone(), proposal,
        )?.with_io(self.io.append_records, self.io.transport.interval());
        writer.seal_policy = self.seal_policy.clone();
        writer.timed_authority = self.timed_authority.clone();
        Ok(writer)
    }

    fn with_io(mut self, append_records: usize, interval: std::time::Duration) -> Self {
        self.io = Arc::new(Io {
            transport: Arc::new(Certifying::new(self.io.transport.inner().clone(), interval)),
            proposal: self.io.proposal,
            append_records,
            lane_timeout: self.io.lane_timeout,
        });
        self
    }

    /// Negative control for append amortization: limit each keeper append to `records`.
    #[cfg(test)]
    fn with_append_records(self, records: usize) -> Self {
        let interval = self.io.transport.interval();
        self.with_io(records, interval)
    }

    /// How often the newest certified head rides on requests to each keeper.
    /// Zero piggybacks it on every request.
    pub fn with_certify_interval(self, interval: std::time::Duration) -> Self {
        let records = self.io.append_records;
        self.with_io(records, interval)
    }

    pub fn with_seal_policy(mut self, policy: Arc<dyn SealPolicy>) -> Self {
        self.seal_policy = Some(policy);
        self
    }

    /// Confirm the published head with a fresh quorum for this writer's sealed
    /// epoch. A successor at the same record position still fences this call.
    pub async fn confirm_writer_head(&self, stream: StreamId, epoch: Epoch) -> Result<Lsn> {
        let stream = self.stream(stream).await?;
        let active = match self.active(&stream, epoch) {
            Ok(active) => active,
            Err(error) => return Err(self.authority(&stream, epoch, error).await),
        };
        let _placement = active
            .reconfiguring
            .try_read()
            .map_err(|_| JournalError::Unavailable)?;
        // A failed reconfiguration may have sent its link without settling it.
        // Until that link resolves, the previous ensemble cannot prove authority.
        if active.state.lock().proposer.governing() != stream.ensemble() {
            return Err(JournalError::Unavailable);
        }
        head::writer(&self.io, &stream, &active).await
    }

    /// Drop this client's completed proposer at the caller's known published
    /// tail. This neither releases the keeper's promise nor starts a new epoch.
    pub async fn release_finished_writer(&self, id: StreamId, epoch: Epoch, through: Lsn) -> bool {
        let Some(stream) = self.streams.lock().get(&id).cloned() else {
            return false;
        };
        let mut recovery = stream.mutation.lock().await;
        let Ok(active) = self.active(&stream, epoch) else {
            return false;
        };
        let _placement = active.reconfiguring.write().await;
        let ensemble = stream.ensemble();
        let chain = {
            let streams = self.streams.lock();
            if !streams.get(&id).is_some_and(|current| Arc::ptr_eq(current, &stream)) {
                return false;
            }
            let mut current = stream.active.lock();
            if !current.as_ref().is_some_and(|current| Arc::ptr_eq(current, &active)) {
                return false;
            }
            let Some(chain) = active.finish(through) else {
                return false;
            };
            current.take();
            *recovery = None;
            chain
        };
        let io = self.io.clone();
        let ballot = active.epoch;
        tokio::spawn(async move { io.send_final_certificate(id, ballot, through, chain, ensemble).await });
        true
    }

    /// The newest certified head of `stream` this writer assembled.
    #[cfg(test)]
    fn certified_head(&self, stream: StreamId) -> Option<journal_history::Certificate> {
        self.io.transport.head(stream)
    }

    /// The stream as this writer knows it, or as the roster reports it.
    async fn stream(&self, id: StreamId) -> Result<Arc<Stream>> {
        if let Some(stream) = self.streams.lock().get(&id) {
            return Ok(stream.clone());
        }
        let known = self.locate(id).await?;
        let located =
            Stream::new(id, known.ensemble, Some(known.chain), known.head).with_links(known.links);
        Ok(self
            .streams
            .lock()
            .entry(id)
            .or_insert_with(|| Arc::new(located))
            .clone())
    }

    async fn seal_stream(&self, stream: &Arc<Stream>, epoch: Epoch) -> Result<Lsn> {
        self.seal_stream_as(stream, epoch, SealIntent::Legacy).await
    }

    async fn seal_stream_as(&self, stream: &Arc<Stream>, epoch: Epoch, intent: SealIntent) -> Result<Lsn> {
        let mut recovery = stream.mutation.lock().await;
        if matches!(intent, SealIntent::Legacy)
            && stream.known_links().iter().any(|link| matches!(link.kind, LinkKind::Stabilize { .. }))
        {
            return Err(JournalError::Unavailable);
        }
        let active = stream.active.lock().clone();
        let newer = match &active {
            Some(active) if active.epoch > epoch => Some(active.epoch),
            Some(active) if active.epoch == epoch => {
                if matches!(intent, SealIntent::Legacy) && active.grant.lock().is_some()
                    || matches!(intent, SealIntent::Managed) && active.grant.lock().is_none()
                {
                    return Err(JournalError::Unavailable);
                }
                if let SealIntent::Close(close) = intent {
                    if !active.recovery.is_closed() { return Err(JournalError::Fenced { current: epoch }); }
                    close.check(active.recovery.tail(), active.recovery.retained.floor, true, active.recovery.close_destination())?;
                }
                active.retry_lanes();
                return head::check(&self.io, stream, Some(active.clone())).await;
            }
            _ => recovery
                .as_ref()
                .map(|recovery| recovery.epoch)
                .filter(|known| *known > epoch),
        };
        if let Some(known) = newer {
            drop(recovery);
            return Err(self
                .io
                .current_fence(stream.id, stream.ensemble(), known)
                .await);
        }
        if let Some(selected) = recovery.as_ref()
            && selected.epoch == epoch && matches!(intent, SealIntent::Close(_)) && !selected.is_closed()
        {
            return Err(JournalError::Fenced { current: epoch });
        }
        if recovery.as_ref().is_none_or(|r| r.epoch != epoch) {
            match recovery::choose(&self.io, stream, epoch, intent).await? {
                Chosen::History(history) => *recovery = Some(history),
                Chosen::Stale(reports) => {
                    // Members hold a newer committed chain. Follow it as far as
                    // its links verify, with the shares every member keeps; the
                    // caller then seals on the ensemble it names.
                    let stale: Vec<Vec<journal_history::CertifiedLink>> =
                        reports.into_iter().map(|(_, links)| links).collect();
                    match self.chain_of_with(stream.id, stale.clone()).await {
                        Ok(known) if known.head > stream.chain_head() => {
                            let next =
                                self.rebind(stream, known.ensemble, Some(known.chain), known.head);
                            *next.links.lock() = known.links;
                        }
                        // A member committed a link whose certificate is not yet
                        // assembled: its writer stopped before the other members
                        // committed it. The link continues the known chain, and the
                        // member that committed it saw it on a majority of the
                        // ensemble before it, so any seal adopts it. Seal after it,
                        // which commits it on the rest.
                        _ => stream.learn(&stale),
                    }
                    return Err(JournalError::Unavailable);
                }
            }
        }
        // Keep the selected history across lost replies or cancellation at this epoch.
        let selected = recovery.as_ref().unwrap();
        if let Some(seal) = selected.seal_link() {
            self.io.transport.propose(stream.id, seal.clone());
        }
        let active = Active::start(self.io.clone(), stream, selected.clone());
        active.ready().await?;
        let head = selected.tail();
        active.published(head).await?;
        stream.committed(&active.tip());
        // The adopted history may have named a new ensemble.
        *stream.ensemble.lock() = active.state.lock().proposer.governing();
        self.watch(stream, &active);
        if let Some(previous) = stream.active.lock().replace(active) {
            // The new epoch adopted and published some of the old epoch's pending
            // appends. Those committed, so they must not report a fence.
            previous.close_resealed(epoch, selected);
        }
        if let SealIntent::Close(close) = intent {
            close.check(head, selected.retained.floor, selected.is_closed(), selected.close_destination())?;
        }
        Ok(head)
    }

    fn active(&self, stream: &Stream, epoch: Epoch) -> Result<Arc<Active>> {
        let active = stream.active.lock();
        let Some(active) = active.as_ref() else { return Err(JournalError::Unavailable); };
        let grant = *active.grant.lock();
        let current = grant.map_or(active.epoch, |grant| grant.generation);
        if current == epoch && grant.is_none_or(|grant| grant.holds(self.grant_actor())) {
            Ok(active.clone())
        } else if current > epoch {
            Err(JournalError::Fenced { current })
        } else {
            Err(JournalError::Unavailable)
        }
    }

    /// Publish the final record head of a data stream and pin its retained floor.
    /// Retries return the same head, including after a new writer takes over.
    pub async fn close(&self, stream: StreamId) -> Result<Lsn> {
        self.close_selected(stream, CloseSelection { at: None, destination: None }).await
    }

    /// Close only if recovery chooses this exact record head and retained floor.
    /// A mismatched election publishes an open seal so the adopted prefix stays readable for the next writer.
    pub async fn close_at(&self, stream: StreamId, head: Lsn, floor: Lsn) -> Result<Lsn> {
        self.close_selected(stream, CloseSelection { at: Some((head, floor)), destination: None }).await
    }

    /// Certifies an opaque destination digest in the permanent close.
    /// A retry must name the same destination and satisfy any supplied bounds.
    pub async fn close_for(&self, stream: StreamId, at: Option<(Lsn, Lsn)>, destination: journal_history::Digest) -> Result<Lsn> {
        self.close_selected(stream, CloseSelection { at, destination: Some(destination) }).await
    }

    /// Settle the accepted head under a new ballot while preserving the stream's grant mode.
    pub async fn settle(&self, stream: StreamId) -> Result<Lsn> {
        let mut last = JournalError::Unavailable;
        for _ in 0..MOVES {
            match self.following(stream, |stream| async move {
                self.recover_for(&stream, SealIntent::Settle).await
            }).await {
                Err(error @ (JournalError::Fenced { .. } | JournalError::Unavailable)) => last = error,
                result => return result,
            }
        }
        Err(last)
    }

    async fn recover_for(&self, stream: &Arc<Stream>, intent: SealIntent) -> Result<Lsn> {
        let current = self.promised(stream).await?;
        let epoch = Epoch(current.0.checked_add(1).ok_or(JournalError::Unavailable)?);
        if let Some(policy) = &self.seal_policy {
            policy.authorize(stream.id, epoch, self.io.transport.identity())?;
        }
        self.seal_stream_as(stream, epoch, intent).await
    }

    async fn close_selected(&self, stream: StreamId, close: CloseSelection) -> Result<Lsn> {
        if stream == self.anchor.stream() {
            return Err(JournalError::Conflict { head: Lsn(0) });
        }
        const CLOSE_ATTEMPTS: usize = 4;
        for attempt in 0..=CLOSE_ATTEMPTS {
            let known = self.chain_of(stream).await?;
            let tip = known.chain.checkpoint();
            if tip.deleted {
                return Err(JournalError::Deleted);
            }
            if journal_history::StreamGenesis::is_namespace(&known.genesis) {
                return Err(JournalError::Conflict { head: tip.at });
            }
            if let Some(floor) = tip.closed_floor {
                close.check(tip.at, floor, true, tip.close_destination)?;
                return Ok(tip.at);
            }
            if tip.grant.and_then(|grant| grant.roster).is_some_and(|roster| {
                roster.authority() != self.funding_authority()
            }) {
                return Err(JournalError::Unavailable);
            }
            if attempt == CLOSE_ATTEMPTS {
                break;
            }
            let sealed = self
                .following(stream, |stream| async move { self.recover_for(&stream, SealIntent::Close(close)).await })
                .await;
            if !matches!(
                sealed,
                Ok(_) | Err(JournalError::Fenced { .. } | JournalError::Unavailable)
            ) {
                return sealed;
            }
        }
        Err(JournalError::Unavailable)
    }

    /// Read a fresh published prefix with its retained floor and bookmark.
    pub async fn observed_head(&self, stream: StreamId) -> Result<ObservedHead> {
        self.following(stream, |stream| async move {
            head::observed_head(&self.io, &stream).await
        })
        .await
    }

    /// Returns a fresh quorum-confirmed published index for writer recovery.
    /// Every acknowledged append was published to a quorum. Accepted entries
    /// beyond this index are resolved by the next seal.
    pub async fn published_head(&self, stream: StreamId) -> Result<Lsn> {
        self.following(stream, |stream| async move {
            head::published_head(&self.io, &stream).await
        })
        .await
    }

    /// Returns the published recovery head together with its retention metadata.
    pub async fn published_prefix(&self, stream: StreamId) -> Result<ObservedHead> {
        self.following(stream, |stream| async move {
            head::published_prefix(&self.io, &stream).await
        })
        .await
    }

    /// Recover a published prefix by finishing interrupted publication on a matching voter.
    pub async fn recover_published_prefix(&self, stream: StreamId) -> Result<ObservedHead> {
        self.following(stream, |stream| async move {
            head::recover_published_prefix(&self.io, &stream).await
        })
        .await
    }

    /// Advance the retained floor and name one published record at or above it.
    pub async fn trim_with_bookmark(
        &self,
        stream: StreamId,
        epoch: Epoch,
        through: Lsn,
        bookmark: Lsn,
    ) -> Result<()> {
        let stream = self.stream(stream).await?;
        self.trim_stream(&stream, epoch, through, Some(bookmark))
            .await
    }

    /// Index a committed checkpoint without moving the retained floor.
    pub async fn mark_replay(
        &self,
        stream: StreamId,
        epoch: Epoch,
        through: Lsn,
        at: Lsn,
    ) -> Result<()> {
        let stream = self.stream(stream).await?;
        self.update_retention(
            &stream,
            epoch,
            Kind::MarkReplay {
                epoch,
                mark: ReplayBookmark { through, at },
            },
        )
        .await
    }

    async fn trim_stream(
        &self,
        stream: &Arc<Stream>,
        epoch: Epoch,
        through: Lsn,
        bookmark: Option<Lsn>,
    ) -> Result<()> {
        self.update_retention(
            stream,
            epoch,
            Kind::Trim {
                epoch,
                through,
                bookmark,
            },
        )
        .await
    }

    async fn update_retention(&self, stream: &Arc<Stream>, epoch: Epoch, kind: Kind) -> Result<()> {
        let _mutation = stream.mutation.lock().await;
        let active = match self.active(stream, epoch) {
            Ok(active) => active,
            Err(error) => return Err(self.authority(stream, epoch, error).await),
        };
        // A concurrent learner could otherwise join with the old floor after we
        // acknowledged the trim on the ensemble it just replaced.
        let _placement = active.reconfiguring.read().await;
        // A cancelled change may release the lock with its link still unsettled.
        if active.state.lock().proposer.tip() != stream.chain_head() {
            return Err(JournalError::Unavailable);
        }
        let ensemble = stream.ensemble();
        let head = active.head();
        let mut kind = kind;
        match &mut kind {
            Kind::Trim { epoch, .. } | Kind::MarkReplay { epoch, .. } => *epoch = active.epoch,
            Kind::Create { .. } => unreachable!("creation establishes the stream"),
        }
        let required = match &kind {
            Kind::Trim {
                through, bookmark, ..
            } => (*through).max(bookmark.unwrap_or(*through)),
            Kind::MarkReplay { mark, .. } => mark.at,
            Kind::Create { .. } => unreachable!("creation establishes the stream"),
        };
        if required <= head {
            active.published(required).await?;
        }
        // Trim replies establish the current fence and cover the requested
        // head even if the local snapshot is behind.
        let floor = driver::run(
            &*self.io.transport,
            Mutation::new(kind, stream.id, ensemble),
            Some(driver::RPC_TIMEOUT),
        )
        .await
        .map_err(|error| match error {
            JournalError::Conflict { .. } if required > head => JournalError::Conflict { head },
            error => error,
        })?;
        active.trim(floor);
        Ok(())
    }

    /// Run `operation`, following the stream after a reconfiguration. An
    /// `Unavailable` result can mean that the stream moved. The writer then
    /// locates it again and follows a longer chain.
    async fn following<T, F>(&self, id: StreamId, operation: impl Fn(Arc<Stream>) -> F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        let mut stream = self.stream(id).await?;
        for _ in 0..MOVES {
            match operation(stream.clone()).await {
                Err(JournalError::Unavailable) => match self.follow(&stream).await? {
                    Some(next) => stream = next,
                    None => return Err(JournalError::Unavailable),
                },
                result => return result,
            }
        }
        operation(stream).await
    }

    /// The stream's newer placement, if this writer already followed one or
    /// the roster reports one.
    /// A stream whose chain ends in a `Delete` reports it.
    async fn follow(&self, stream: &Arc<Stream>) -> Result<Option<Arc<Stream>>> {
        let current = self.streams.lock().get(&stream.id).cloned();
        if let Some(current) = current.filter(|current| !Arc::ptr_eq(current, stream)) {
            return Ok(Some(current));
        }
        match self.locate(stream.id).await {
            Ok(known) if known.head > stream.chain_head() => {
                let next = self.rebind(stream, known.ensemble, Some(known.chain), known.head);
                *next.links.lock() = known.links;
                Ok(Some(next))
            }
            Err(JournalError::Deleted) => Err(JournalError::Deleted),
            _ => Ok(None),
        }
    }

    fn rebind(
        &self,
        stream: &Arc<Stream>,
        ensemble: [KeeperId; 3],
        chain: Option<Chain>,
        chain_head: LinkIndex,
    ) -> Arc<Stream> {
        let mut streams = self.streams.lock();
        let entry = streams.entry(stream.id).or_insert_with(|| stream.clone());
        if Arc::ptr_eq(entry, stream) {
            *entry = Arc::new(
                Stream::new(stream.id, ensemble, chain, chain_head)
                    .with_links(stream.known_links()),
            );
            // A newer epoch sealed the moved stream, which fenced this writer.
            // Pending appends may already be on a keeper whose history the
            // successor adopted, so they fail as `Unavailable`, not as a
            // definite fence. The next append finds no active writer and
            // reports the fence from the new ensemble.
            if let Some(active) = stream.active.lock().take() {
                active.close(JournalError::Unavailable);
            }
        }
        entry.clone()
    }

    // A client without an active writer still reports a known remote fence or terminal state.
    async fn authority(
        &self,
        stream: &Stream,
        epoch: Epoch,
        fallback: JournalError,
    ) -> JournalError {
        if matches!(fallback, JournalError::Deleted) {
            return fallback;
        }
        let managed = stream.active.lock().as_ref().is_some_and(|active| active.grant.lock().is_some());
        if managed || stream.known_links().iter().any(|link| matches!(link.kind, LinkKind::Stabilize { .. })) {
            return match self.chain_of(stream.id).await {
                Ok(known) if known.chain.checkpoint().epoch > epoch => JournalError::Fenced { current: known.chain.checkpoint().epoch },
                Ok(_) if matches!(fallback, JournalError::Conflict { .. } | JournalError::Trimmed { .. }) => fallback,
                _ => JournalError::Unavailable,
            };
        }
        match fallback {
            JournalError::Fenced { current } => {
                return self
                    .io
                    .current_fence(stream.id, stream.ensemble(), current)
                    .await;
            }
            _ => {}
        }
        let mut calls = FuturesUnordered::from_iter(stream.ensemble().map(|keeper| {
            self.io.call(
                keeper,
                Request::Check {
                    stream: stream.id,
                    epoch,
                },
            )
        }));
        let mut errors = Vec::new();
        while let Some(reply) = calls.next().await {
            match reply {
                Ok(Reply::Checked(view)) => {
                    if let Some((current, identity, proposal)) = view.promised {
                        if current > epoch
                            || (current == epoch
                                && (&identity != self.io.transport.identity()
                                    || proposal != self.io.proposal))
                        {
                            errors.push(JournalError::Fenced { current });
                        }
                    }
                }
                Err(error) => errors.push(error),
                _ => {}
            }
        }
        // Equal-epoch seal races can leave a losing promise on the third keeper.
        // A local refusal must not be replaced by that keeper's fence.
        if errors
            .iter()
            .filter(|error| matches!(error, JournalError::Fenced { .. }))
            .count()
            < QUORUM
        {
            errors.retain(|error| !matches!(error, JournalError::Fenced { .. }));
        }
        match refusal(&errors) {
            JournalError::Unavailable => fallback,
            error => error,
        }
    }
}

impl Stream {
    fn ensemble(&self) -> [KeeperId; 3] {
        *self.ensemble.lock()
    }

    fn chain_head(&self) -> LinkIndex {
        LinkIndex(self.chain_head.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Record a link this writer committed, after the links it knows.
    fn committed(&self, link: &journal_history::Link) {
        self.chain_head
            .fetch_max(link.index.0, std::sync::atomic::Ordering::AcqRel);
        let mut links = self.links.lock();
        if links.len() as u64 + 1 == link.index.0 {
            links.push(link.clone());
        }
    }

    /// Close `active`, which a higher epoch fenced, and stop serving appends
    /// from it: the next append finds no open epoch and reports the fence
    /// the ensemble's promises show.
    fn abandon(&self, active: &Active) {
        let mut open = self.active.lock();
        if open
            .as_ref()
            .is_some_and(|open| std::ptr::eq(Arc::as_ptr(open), active))
        {
            open.take();
        }
        drop(open);
        active.abandon();
    }

    /// Learn the links after the known ones that continue them by digest,
    /// from links members reported as committed.
    fn learn(&self, reports: &[Vec<journal_history::CertifiedLink>]) {
        let Some(genesis) = self.chain.as_ref().and_then(|chain| chain.at(LinkIndex(0))) else {
            return;
        };
        let genesis = genesis.digest;
        loop {
            let (next, previous) = {
                let links = self.links.lock();
                let previous = links.last().map_or(genesis, journal_history::Link::digest);
                (LinkIndex(links.len() as u64 + 1), previous)
            };
            let Some(link) = reports
                .iter()
                .flatten()
                .map(|certified| &certified.link)
                .find(|link| {
                    link.index == next && link.previous == previous && link.stream == self.id
                })
            else {
                return;
            };
            self.committed(link);
        }
    }

    /// The committed links this writer knows from link 1.
    fn known_links(&self) -> Vec<journal_history::Link> {
        self.links.lock().clone()
    }

    fn with_links(self, links: Vec<journal_history::Link>) -> Self {
        *self.links.lock() = links;
        self
    }

    fn new(
        id: StreamId,
        ensemble: [KeeperId; 3],
        chain: Option<Chain>,
        chain_head: LinkIndex,
    ) -> Self {
        Self {
            id,
            ensemble: Mutex::new(ensemble),
            chain,
            chain_head: chain_head.0.into(),
            links: Mutex::default(),
            mutation: AsyncMutex::default(),
            opening: OnceLock::new(),
            active: Mutex::default(),
            heads: Mutex::default(),
        }
    }
}

impl Journal for Writer {
    /// Idempotent: an identical genesis returns the same stream. The genesis
    /// must name this writer's journal and its keys must be the roster's at
    /// its roster link. Returns once two members hold it.
    fn create(&self, genesis: Genesis) -> BoxFuture<'_, Result<StreamId>> {
        Box::pin(async move {
            let id = genesis.stream_id();
            let chain = self.verify_genesis(id, &genesis).await?;
            let roster = if id == self.anchor.stream() {
                Vec::new()
            } else {
                self.roster_prefix(&genesis)?
            };
            let stream = self
                .streams
                .lock()
                .entry(id)
                .or_insert_with(|| {
                    Arc::new(Stream::new(
                        id,
                        authority::keepers(&chain),
                        Some(chain),
                        LinkIndex(0),
                    ))
                })
                .clone();
            let _mutation = stream.mutation.lock().await;
            driver::run_detached(
                self.io.transport.clone(),
                Mutation::new(
                    Kind::Create { genesis, roster },
                    stream.id,
                    stream.ensemble(),
                ),
            )
            .await
            .map(|_| id)
        })
    }

    fn seal(&self, stream: StreamId, epoch: Epoch) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            if let Some(policy) = &self.seal_policy {
                policy.authorize(stream, epoch, self.io.transport.identity())?;
            }
            self.following(stream, |stream| async move {
                self.seal_stream(&stream, epoch).await
            })
            .await
        })
    }

    fn append(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Bytes>,
    ) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            let stream = self.stream(stream).await?;
            let active = match self.active(&stream, epoch) {
                Ok(active) => active,
                Err(error) => return Err(self.authority(&stream, epoch, error).await),
            };
            if records.is_empty() {
                return Err(JournalError::Conflict {
                    head: active.head(),
                });
            }
            if records.len() > MAX_APPEND_RECORDS {
                return Err(JournalError::TooLarge {
                    max: MAX_APPEND_RECORDS,
                });
            }
            // A lone record is bounded only by the keepers' record limit.
            if records.len() > 1 && records.iter().map(Bytes::len).sum::<usize>() > MAX_APPEND_BYTES
            {
                return Err(JournalError::TooLarge {
                    max: MAX_APPEND_BYTES,
                });
            }
            let entries = records.into_iter().map(Entry::Ordinary).collect();
            match active.append_batch(at, entries).await {
                Err(error @ (JournalError::Conflict { .. } | JournalError::Trimmed { .. } | JournalError::Fenced { .. })) => {
                    Err(self.authority(&stream, epoch, error).await)
                }
                result => result,
            }
        })
    }

    fn read(
        &self,
        stream: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Page>> {
        Box::pin(async move {
            self.following(stream, |stream| async move {
                read::read(&self.io, &stream, from, max, wait).await
            })
            .await
        })
    }

    fn head(&self, stream: StreamId) -> BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            self.following(stream, |stream| head::head(self.io.clone(), stream))
                .await
        })
    }

    fn trim(&self, stream: StreamId, epoch: Epoch, through: Lsn) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let stream = self.stream(stream).await?;
            self.trim_stream(&stream, epoch, through, None).await
        })
    }

    fn delete(&self, stream: StreamId) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.following(
                stream,
                |stream| async move { self.delete_stream(&stream).await },
            )
            .await
        })
    }
}

impl Writer {
    /// Commit a `Delete` link. A writer without an epoch first seals at the
    /// promised epoch plus one.
    async fn delete_stream(&self, stream: &Arc<Stream>) -> Result<()> {
        let open = stream
            .active
            .lock()
            .clone()
            .filter(|active| !active.closed());
        let active = match open {
            Some(active) => active,
            None => {
                let epoch = match self.promised(stream).await {
                    Ok(promised) => Epoch(promised.0.checked_add(1).ok_or(JournalError::Unavailable)?),
                    Err(JournalError::Deleted) => return Ok(()),
                    Err(error) => return Err(error),
                };
                let tip = self.chain_of(stream.id).await?.chain.checkpoint();
                let managed = tip.grant.is_some();
                if managed && tip.closed_floor.is_none() {
                    return Err(JournalError::Unavailable);
                }
                let intent = if managed { SealIntent::Managed } else { SealIntent::Legacy };
                self.seal_stream_as(stream, epoch, intent).await?;
                stream
                    .active
                    .lock()
                    .clone()
                    .ok_or(JournalError::Unavailable)?
            }
        };
        let mut recovery = stream.mutation.lock().await;
        active.delete().await?;
        stream.committed(&active.tip());
        stream.active.lock().take();
        *recovery = None;
        self.io.transport.forget(stream.id);
        Ok(())
    }

    /// The highest epoch a quorum of the ensemble reports promised.
    async fn promised(&self, stream: &Stream) -> Result<Epoch> {
        self.io.promised(stream.id, stream.ensemble()).await
    }
}

impl Io {
    /// The fence to report, raised from `known` to the newest promise a quorum of
    /// `ensemble` holds now. A fence learned before the call can predate a
    /// newer seal, and every completed seal holds promises from a majority.
    async fn current_fence(
        &self,
        stream: StreamId,
        ensemble: [KeeperId; 3],
        known: Epoch,
    ) -> JournalError {
        match self.promised(stream, ensemble).await {
            Ok(promised) => JournalError::Fenced {
                current: known.max(promised),
            },
            Err(JournalError::Deleted) => JournalError::Deleted,
            Err(_) => JournalError::Unavailable,
        }
    }

    /// The highest epoch a quorum of `ensemble` reports promised for `stream`.
    async fn promised(&self, stream: StreamId, ensemble: [KeeperId; 3]) -> Result<Epoch> {
        let mut calls = FuturesUnordered::from_iter(ensemble.map(|keeper| {
            self.call(
                keeper,
                Request::Check {
                    stream,
                    epoch: Epoch(0),
                },
            )
        }));
        let mut epochs = Vec::new();
        let mut errors = Vec::new();
        while let Some(reply) = calls.next().await {
            match reply {
                Ok(Reply::Checked(view)) => {
                    epochs.push(view.promised.map_or(Epoch(0), |(epoch, ..)| epoch))
                }
                Ok(_) => errors.push(JournalError::Unavailable),
                Err(error) => errors.push(error),
            }
        }
        if epochs.len() < QUORUM {
            return Err(refusal(&errors));
        }
        Ok(epochs.into_iter().max().unwrap())
    }

    async fn call(&self, keeper: KeeperId, request: Request) -> Result<Reply> {
        let wait = match &request {
            Request::Read { wait_ms, .. } => Duration::from_millis((*wait_ms).into()),
            _ => Duration::ZERO,
        };
        match tokio::time::timeout(
            wait + driver::RPC_TIMEOUT,
            self.transport.call(keeper, request),
        )
        .await
        {
            Ok(Ok(Reply::Refused(refusal))) => Err(map_refusal(refusal)),
            Ok(Ok(reply)) => Ok(reply),
            _ => Err(JournalError::Unavailable),
        }
    }

    async fn publish(
        &self,
        keeper: KeeperId,
        stream: StreamId,
        epoch: Epoch,
        head: Lsn,
        chain_head: LinkIndex,
    ) -> Result<Lsn> {
        self.publish_with_certificate(keeper, stream, epoch, head, chain_head, None).await
    }

    async fn publish_with_certificate(
        &self, keeper: KeeperId, stream: StreamId, epoch: Epoch, head: Lsn,
        chain_head: LinkIndex, certified: Option<crate::stream::wire::Certified>,
    ) -> Result<Lsn> {
        match self
            .call(
                keeper,
                Request::Append {
                    stream,
                    epoch,
                    at: Lsn(head.0 + 1),
                    entries: Vec::new(),
                    head,
                    chain_head,
                    certified,
                },
            )
            .await?
        {
            Reply::Appended { tail, .. } if tail >= head => Ok(tail),
            _ => Err(JournalError::Unavailable),
        }
    }

    async fn send_final_certificate(
        &self, stream: StreamId, epoch: Epoch, head: Lsn, chain: LinkIndex, ensemble: [KeeperId; 3],
    ) {
        if self.transport.head(stream).and_then(|certificate| certificate.statement.head().copied())
            .is_none_or(|certified| certified.size < head.0)
        {
            let _ = futures::future::join_all(ensemble.map(|keeper| self.publish(keeper, stream, epoch, head, chain))).await;
        }
        futures::future::join_all(ensemble.map(|keeper| async move {
            if let Some(certified) = self.transport.final_certificate(stream, keeper) {
                let _ = self.publish_with_certificate(keeper, stream, epoch, head, chain, Some(certified)).await;
            }
        })).await;
    }
}

/// Each slot owns one call on the stream's distinct, fixed ensemble.
async fn quorum<T, F>(calls: [F; 3]) -> Result<[T; QUORUM]>
where
    F: Future<Output = Result<T>>,
{
    let mut calls = FuturesUnordered::from_iter(calls);
    let mut first = None;
    let mut errors = Vec::new();
    while let Some(reply) = calls.next().await {
        match reply {
            Ok(value) => {
                if let Some(previous) = first.take() {
                    return Ok([previous, value]);
                }
                first = Some(value);
            }
            Err(error) => errors.push(error),
        }
    }
    Err(refusal(&errors))
}

#[cfg(test)]
mod tests;
