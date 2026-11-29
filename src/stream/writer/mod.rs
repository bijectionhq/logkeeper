//! Writer-driven stream journal over an authenticated keeper transport.

mod append;
#[cfg(feature = "stream")]
mod authenticated;
mod authority;
mod certify;
pub(super) mod decision;
mod head;
mod read;
mod recovery;
mod timed;

pub use super::timed::{TimedOriginal, TimedOriginalProof};

use std::{collections::HashMap, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::{
    BoxFuture, Epoch, Genesis, Identity, Journal, JournalError, Lsn, MAX_APPEND_RECORDS, Page,
    Result, StreamId,
};
use journal_history::{Anchor, Chain};
use parking_lot::Mutex;
use tokio::sync::{Mutex as AsyncMutex, oneshot};

use self::{
    append::Active,
    authority::{Located, SharedJournal, VerifiedJournal},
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
    wire::{KeeperId, LinkIndex, Reply, Request, Transport},
};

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
    seal_policy: Option<Arc<dyn SealPolicy>>,
    timed_authority: Option<Arc<timed::Authority>>,
    /// The installed keeper key set for authenticated history proofs.
    #[cfg(feature = "stream")]
    authentication: Option<Arc<super::authenticated::KeeperKeys>>,
}

struct Io {
    /// Piggybacks certificates and gathers shares on every stream request.
    transport: Arc<Certifying>,
    proposal: u128,
    /// Most pending records one lane sends in a single keeper append.
    append_records: usize,
    /// One authenticated-history seed at a time per stream and target keeper. A
    /// keeper stages one seed per stream, so two concurrent seeds would restart
    /// each other's staging.
    #[cfg_attr(not(feature = "stream"), allow(dead_code))]
    seeding: Mutex<HashMap<(StreamId, KeeperId), Arc<AsyncMutex<()>>>>,
}

type Heads = Vec<oneshot::Sender<Result<Lsn>>>;

/// Most bytes in one `append` batch of several records, matching a keeper's
/// per-stream round budget.
const MAX_APPEND_BYTES: usize = 4 * 1024 * 1024;

/// Moves one call follows, enough for a second reconfiguration during the call.
const MOVES: usize = 3;

struct Stream {
    id: StreamId,
    ensemble: [KeeperId; 3],
    /// The verified chain, when some keeper served it or this writer created
    /// the stream.
    chain: Option<Chain>,
    /// The newest committed link this writer knows: its seals carry it.
    chain_head: std::sync::atomic::AtomicU64,
    /// The committed links from link 1, as far as this writer holds them
    /// contiguously. A seal adopts them without asking a keeper again.
    links: Mutex<Vec<journal_history::Link>>,
    mutation: AsyncMutex<Option<Recovery>>,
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
                proposal: uuid::Uuid::new_v4().as_u128(),
                append_records: append::APPEND_RECORDS,
                seeding: Mutex::default(),
            }),
            keepers,
            journal: Arc::new(Mutex::new(VerifiedJournal::new(&anchor))),
            anchor: Arc::new(anchor),
            streams: Arc::default(),
            seal_policy: None,
            timed_authority: None,
            #[cfg(feature = "stream")]
            authentication: None,
        })
    }

    fn with_io(mut self, append_records: usize, interval: std::time::Duration) -> Self {
        self.io = Arc::new(Io {
            transport: Arc::new(Certifying::new(self.io.transport.inner().clone(), interval)),
            proposal: self.io.proposal,
            append_records,
            seeding: Mutex::default(),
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

    /// Interim (deleted with the sweep in P6 and P9): supplies the placement
    /// of a stream that a replacement moved, before this writer opens it.
    pub fn bind_ensemble(&self, stream: StreamId, ensemble: [KeeperId; 3]) -> Result<()> {
        if ensemble
            .iter()
            .enumerate()
            .any(|(i, id)| ensemble[..i].contains(id) || id.0 == 0)
        {
            return Err(JournalError::Unavailable);
        }
        let mut streams = self.streams.lock();
        let entry = streams
            .entry(stream)
            .or_insert_with(|| Arc::new(Stream::new(stream, ensemble, None, LinkIndex(0))));
        if entry.ensemble != ensemble {
            return Err(JournalError::Unavailable);
        }
        Ok(())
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
        let located = match self.locate(id).await? {
            Located::Chain(known) => Stream::new(id, known.ensemble, Some(known.chain), known.head)
                .with_links(known.links),
            Located::Ensemble(ensemble) => Stream::new(id, ensemble, None, LinkIndex(0)),
        };
        Ok(self
            .streams
            .lock()
            .entry(id)
            .or_insert_with(|| Arc::new(located))
            .clone())
    }

    async fn seal_stream(&self, stream: &Arc<Stream>, epoch: Epoch) -> Result<Lsn> {
        let mut recovery = stream.mutation.lock().await;
        let active = stream.active.lock().clone();
        if let Some(active) = active {
            if active.epoch > epoch {
                return Err(JournalError::Fenced {
                    current: active.epoch,
                });
            }
            if active.epoch == epoch {
                active.retry_lanes();
                return head::check(&self.io, stream, Some(active)).await;
            }
        }
        if let Some(recovery) = recovery.as_ref().filter(|r| r.epoch > epoch) {
            return Err(JournalError::Fenced {
                current: recovery.epoch,
            });
        }
        if recovery.as_ref().is_none_or(|r| r.epoch != epoch) {
            match recovery::choose(&self.io, stream, epoch).await? {
                Chosen::History(history) => *recovery = Some(history),
                Chosen::Stale(links) => {
                    // A member holds a newer committed chain. Follow its verified
                    // links; the caller then seals on the ensemble they name.
                    self.advance(stream, &links);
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
        if let Some(previous) = stream.active.lock().replace(active) {
            // The new epoch adopted and published some of the old epoch's pending
            // appends. Those committed, so they must not report a fence.
            previous.close_resealed(epoch, selected);
        }
        Ok(head)
    }

    fn active(&self, stream: &Stream, epoch: Epoch) -> Result<Arc<Active>> {
        let active = stream.active.lock();
        match active.as_ref() {
            Some(active) if active.epoch == epoch => Ok(active.clone()),
            Some(active) if active.epoch > epoch => Err(JournalError::Fenced {
                current: active.epoch,
            }),
            _ => Err(JournalError::Unavailable),
        }
    }

    async fn trim_stream(&self, stream: &Arc<Stream>, epoch: Epoch, through: Lsn) -> Result<()> {
        let _mutation = stream.mutation.lock().await;
        let active = match self.active(stream, epoch) {
            Ok(active) => active,
            Err(error) => return Err(self.authority(stream, epoch, error).await),
        };
        let head = active.head();
        if through <= head {
            active.published(through).await?;
        }
        // Trim replies establish the current fence and cover the requested
        // head even if the local snapshot is behind.
        let floor = driver::run(
            &*self.io.transport,
            Mutation::new(Kind::Trim { epoch, through }, stream.id, stream.ensemble),
            Some(driver::RPC_TIMEOUT),
        )
        .await
        .map_err(|error| match error {
            JournalError::Conflict { .. } if through > head => JournalError::Conflict { head },
            error => error,
        })?;
        active.trim(floor);
        Ok(())
    }

    /// Run `operation`, following the stream after a reconfiguration. An
    /// `Unavailable` result can mean that the stream moved. The writer then
    /// locates it again, and a move it follows is either a longer verified
    /// chain or, for interim replacements, an ensemble a member reports.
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
            Ok(Located::Chain(known)) if known.head > stream.chain_head() => {
                let next = self.rebind(stream, known.ensemble, Some(known.chain), known.head);
                *next.links.lock() = known.links;
                return Ok(Some(next));
            }
            Err(JournalError::Deleted) => return Err(JournalError::Deleted),
            _ => {}
        }
        // Interim (P6 and P9 delete `Replace`): a replacement moves a stream
        // without a link, so members report the new ensemble in their views.
        let Some(ensemble) = self.reported_ensemble(stream.id).await else {
            return Ok(None);
        };
        Ok((ensemble != stream.ensemble)
            .then(|| self.rebind(stream, ensemble, stream.chain.clone(), stream.chain_head())))
    }

    /// Follow the links that members refusing a seal as stale sent: as far
    /// as they verify, then as far as a majority of each link's governing
    /// ensemble sent it.
    fn advance(
        &self,
        stream: &Arc<Stream>,
        reports: &[(KeeperId, Vec<journal_history::CertifiedLink>)],
    ) -> Option<Arc<Stream>> {
        let start = stream.chain.as_ref()?;
        let chain = reports
            .iter()
            .map(|(_, links)| Self::follow_links(start, links))
            .max_by_key(|chain| chain.checkpoint().index)?;
        let served: Vec<(KeeperId, Vec<journal_history::Link>)> = reports
            .iter()
            .map(|(keeper, links)| {
                (
                    *keeper,
                    links.iter().map(|link| link.link.clone()).collect(),
                )
            })
            .collect();
        // Links past the verified chain extend from the head this writer
        // already knows.
        let known = if chain.checkpoint().index >= stream.chain_head() {
            authority::Known::served(chain, &served)
        } else {
            authority::Known {
                chain,
                head: stream.chain_head(),
                ensemble: stream.ensemble,
                deleted: false,
                links: stream.known_links(),
            }
            .extend(&served)
        };
        (known.head > stream.chain_head()).then(|| {
            let next = self.rebind(stream, known.ensemble, Some(known.chain), known.head);
            *next.links.lock() = known.links;
            next
        })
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
        if matches!(
            fallback,
            JournalError::Fenced { .. } | JournalError::Deleted
        ) {
            return fallback;
        }
        let mut calls = FuturesUnordered::from_iter(stream.ensemble.map(|keeper| {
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
                    if let Some((current, identity, _)) = view.promised {
                        if current > epoch
                            || (current == epoch && &identity != self.io.transport.identity())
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
            ensemble,
            chain,
            chain_head: chain_head.0.into(),
            links: Mutex::default(),
            mutation: AsyncMutex::default(),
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
                Mutation::new(Kind::Create(genesis), stream.id, stream.ensemble),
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
                Err(error @ (JournalError::Conflict { .. } | JournalError::Trimmed { .. })) => {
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
            self.trim_stream(&stream, epoch, through).await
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
                    Ok(promised) => Epoch(promised.0 + 1),
                    Err(JournalError::Deleted) => return Ok(()),
                    Err(error) => return Err(error),
                };
                self.seal_stream(stream, epoch).await?;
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
        let mut calls = FuturesUnordered::from_iter(stream.ensemble.map(|keeper| {
            self.io.call(
                keeper,
                Request::Check {
                    stream: stream.id,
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
}

impl Io {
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
                    certified: None,
                },
            )
            .await?
        {
            Reply::Appended { tail, .. } if tail >= head => Ok(tail),
            _ => Err(JournalError::Unavailable),
        }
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
