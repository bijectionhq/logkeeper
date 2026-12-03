//! The repairer (`writer-driven-endgame.md`, sections 5.6 and 5.7).
//!
//! It handles only what a writer cannot: streams with no live writer,
//! including the journal stream. For a lost keeper it lists the copies that
//! name it, leaves every stream alone unless a majority of its governing
//! ensemble reports it idle and no keeper that answers reports it active,
//! then seals the stream above every promise it observed and calls the
//! same `Writer::reconfigure_lost` a live writer uses. There is one
//! mechanism, not two. It then sends `Discard` to the orphan learners that a
//! failed change left behind and to the departed member.
//!
//! It also restores the records a keeper's scrub found damaged: it lists them
//! with `Damaged`, reads each from another member, checks the copy against
//! the record's certified leaf and sends it back with `Restore`.
//!
//! Safety rests on the keeper rules alone: epochs fence other proposers,
//! including a live writer that was only quiet, a keeper accepts a
//! `Discard` only against a verified chain that excludes it, and a `Restore`
//! only for bytes whose leaf equals its own ledger's. Time only decides when
//! to start. The repairer keeps no state between passes.

use std::{collections::BTreeMap, num::NonZeroUsize, sync::Arc, time::Duration};

use futures::{StreamExt, future::join_all, stream, stream::FuturesUnordered};
use sha2::{Digest as _, Sha256};
use journal_contract::{Journal, JournalError};
use tokio::sync::{Mutex, Semaphore, mpsc};

use crate::stream::{
    proposer::driver,
    wire::*,
    writer::{Reconfiguration, Writer, WriterStats},
};

#[cfg(feature = "stream")]
mod daemon;
#[cfg(feature = "stream")]
pub use daemon::{Config, USAGE, command};

#[cfg(all(test, feature = "testing"))]
mod tests;

/// Fresh-epoch attempts per stream in one pass when another proposer fences the repairer.
const ATTEMPTS: usize = 3;
const DEFAULT_CONCURRENCY: NonZeroUsize = NonZeroUsize::new(8).unwrap();

/// What happened to one stream.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The stream no longer names the lost keeper. `epoch` is the repairer's seal.
    Reconfigured { epoch: Epoch },
    /// The stream's chain already excludes the lost keeper; only stale
    /// copies named it, and the repairer discarded them.
    Discarded,
    /// A writer may be live and replaces the member itself, so the repairer
    /// left the stream alone: a keeper reported activity within `idle_after`,
    /// or fewer than a majority of the governing ensemble reported it idle.
    Active,
    /// No roster keeper qualifies as a spare.
    Degraded,
    /// A second member of the stream's ensemble is lost too.
    Lost,
    /// The change did not complete. A later pass retries it; the protocol keeps
    /// every partial state safe and resumable.
    Failed(String),
}

#[derive(Debug, Default)]
pub struct Report {
    /// Streams found on reachable keepers whose ensemble names the lost keeper.
    pub listed: usize,
    /// Keepers whose listing could not be completed this pass.
    pub incomplete_listings: Vec<KeeperId>,
    /// Copies a keeper dropped on a `Discard` of this pass.
    pub discarded: usize,
    pub outcomes: Vec<(StreamId, Outcome)>,
}

impl Report {
    /// The streams that still need a pass.
    pub fn pending(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|(_, outcome)| {
                matches!(
                    outcome,
                    Outcome::Active | Outcome::Degraded | Outcome::Failed(_)
                )
            })
            .count()
    }
}

/// What one restoration pass did with the damaged records keepers listed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Restorations {
    /// Records a keeper now holds again durably.
    pub restored: usize,
    /// Records still damaged, each with the keeper and why.
    pub unrestored: Vec<(KeeperId, StreamId, Lsn, String)>,
    /// Keepers whose listing could not be completed this pass.
    pub incomplete_listings: Vec<KeeperId>,
}

/// The repairer's gauges (section 12.3): the snapshot of its latest passes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gauges {
    /// Keepers currently declared lost.
    pub keepers_lost: u64,
    /// Streams the passes found with no spare.
    pub streams_degraded: u64,
    /// Streams the passes found with a second member lost.
    pub streams_lost: u64,
    /// Streams that still need a pass.
    pub pending: u64,
    /// Incomplete keeper listings across the latest passes.
    pub incomplete_listings: u64,
}

impl Gauges {
    /// The gauges after one pass per lost keeper, `reports` in order.
    pub fn of<'a>(keepers_lost: usize, reports: impl IntoIterator<Item = &'a Report>) -> Self {
        let mut gauges = Self {
            keepers_lost: keepers_lost as u64,
            ..Self::default()
        };
        for report in reports {
            gauges.pending += report.pending() as u64;
            gauges.incomplete_listings += report.incomplete_listings.len() as u64;
            for (_, outcome) in &report.outcomes {
                match outcome {
                    Outcome::Degraded => gauges.streams_degraded += 1,
                    Outcome::Lost => gauges.streams_lost += 1,
                    _ => {}
                }
            }
        }
        gauges
    }

    /// The repairer's Prometheus text and the repairing writer's counters.
    pub fn render(&self, writer: &WriterStats) -> String {
        let mut out = String::new();
        for (name, help, value) in [
            (
                "logkeeper_repair_keepers_lost",
                "Keepers the repairer currently declares lost.",
                self.keepers_lost,
            ),
            (
                "logkeeper_streams_degraded",
                "Streams the repairer found with no spare for a lost member.",
                self.streams_degraded,
            ),
            (
                "logkeeper_streams_lost",
                "Streams the repairer found with a second member lost.",
                self.streams_lost,
            ),
            (
                "logkeeper_repair_pending",
                "Streams that still name a lost keeper and need another pass.",
                self.pending,
            ),
            (
                "logkeeper_repair_incomplete_listings",
                "Keeper listings that could not finish on the latest repair passes.",
                self.incomplete_listings,
            ),
        ] {
            out.push_str(&format!(
                "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}\n"
            ));
        }
        out.push_str(&writer.render());
        out
    }
}

/// The copies of one stream that name the lost keeper, as keepers list them.
#[derive(Default)]
struct Copies {
    holders: Vec<KeeperId>,
    /// Keepers whose copy lists an ensemble that excludes them.
    learners: Vec<KeeperId>,
}

type ListedCopies = Vec<(StreamId, [KeeperId; 3])>;

/// Departed copies of the same stream share an owner after its repair job finishes.
struct Departure {
    stream: StreamId,
    owner: Arc<Mutex<()>>,
}

/// The repairer: its identity's writer and the keepers it may ask.
pub struct Repairer {
    transport: Arc<dyn Transport>,
    writer: Writer,
    keepers: Vec<KeeperId>,
    idle_after: Duration,
    concurrency: NonZeroUsize,
    /// Serialize passes invoked on this repairer. A daemon pass includes all lost keepers.
    pass: Mutex<()>,
}

impl Repairer {
    /// `keepers` are the keepers to list streams on, spares included.
    /// `writer` must send through `transport`. A stream is sealed only when
    /// a majority of its governing ensemble reports it idle for `idle_after`
    /// and no keeper that answers reports it active.
    pub fn new(
        transport: Arc<dyn Transport>,
        writer: Writer,
        keepers: Vec<KeeperId>,
        idle_after: Duration,
    ) -> Self {
        Self {
            transport,
            writer,
            keepers,
            idle_after,
            concurrency: DEFAULT_CONCURRENCY,
            pass: Mutex::new(()),
        }
    }

    /// The maximum number of streams the repairer works on at once.
    pub fn with_concurrency(mut self, concurrency: NonZeroUsize) -> Self {
        self.concurrency = concurrency;
        self
    }

    /// The repairing writer, for its `stats()`.
    pub fn writer(&self) -> &Writer {
        &self.writer
    }

    /// One pass for `lost`: move every idle stream off it and discard the
    /// copies that no longer belong. Exclude `unavailable` keepers from listing
    /// and idle probes, such as keepers that are also declared lost.
    pub async fn repair(&self, lost: KeeperId, unavailable: &[KeeperId]) -> Report {
        self.repair_lost(&[lost], unavailable).await.pop().unwrap()
    }

    /// One pass over all lost keepers, returning one report per keeper in input order.
    async fn repair_lost(&self, lost: &[KeeperId], unavailable: &[KeeperId]) -> Vec<Report> {
        let _pass = self.pass.lock().await;
        let mut reports = Vec::with_capacity(lost.len());
        let mut jobs = BTreeMap::<StreamId, Vec<_>>::new();
        for (index, &keeper) in lost.iter().enumerate() {
            let (streams, incomplete_listings) = self.affected(keeper, unavailable).await;
            reports.push(Report {
                listed: streams.len(),
                incomplete_listings,
                ..Report::default()
            });
            for (stream, copies) in streams {
                jobs.entry(stream).or_default().push((index, copies));
            }
        }

        let concurrency = self.concurrency.get().min(jobs.len());
        if concurrency == 0 {
            return reports;
        }
        // Departed cleanup shares the bound with repair and learner cleanup.
        let slots = &Semaphore::new(concurrency);
        let (departures, receivers): (Vec<_>, Vec<_>) =
            lost.iter().map(|_| mpsc::unbounded_channel()).unzip();
        let repairing = async move {
            let mut completed = stream::iter(jobs)
                .map(|(stream, targets)| async move {
                    let _slot = slots.acquire().await.unwrap();
                    let mut results = Vec::with_capacity(targets.len());
                    for (index, copies) in targets {
                        let (outcome, dropped) = self
                            .repair_copies(stream, lost[index], unavailable, copies)
                            .await;
                        results.push((index, outcome, dropped));
                    }
                    (stream, results)
                })
                .buffer_unordered(concurrency);
            while let Some((stream, results)) = completed.next().await {
                let owner = Arc::new(Mutex::new(()));
                for (index, outcome, dropped) in results {
                    if needs_cleanup(&outcome) {
                        // A lane closes after a missing reply. Queue only the ID so
                        // the proof is fetched at discard time and need not be buffered.
                        let _ = departures[index].send(Departure {
                            stream,
                            owner: owner.clone(),
                        });
                    }
                    reports[index].discarded += dropped;
                    reports[index].outcomes.push((stream, outcome));
                }
            }
            reports
        };
        let discarding = join_all(
            lost.iter()
                .zip(receivers)
                .map(|(&keeper, receiver)| self.discard_departures(keeper, receiver, slots)),
        );
        let (mut reports, dropped) = tokio::join!(repairing, discarding);
        for (report, dropped) in reports.iter_mut().zip(dropped) {
            report.discarded += dropped;
            report.outcomes.sort_unstable_by_key(|(stream, _)| *stream);
        }
        reports
    }

    async fn repair_copies(
        &self,
        stream: StreamId,
        lost: KeeperId,
        unavailable: &[KeeperId],
        copies: Copies,
    ) -> (Outcome, usize) {
        let reachable = |keeper: &KeeperId| *keeper != lost && !unavailable.contains(keeper);
        let holders: Vec<_> = copies.holders.into_iter().filter(reachable).collect();
        let mut views = self.idleness(stream, &holders).await;
        if views.iter().any(|(_, idle)| !idle) {
            return (Outcome::Active, 0);
        }
        let outcome = match self.writer.verified_authority(stream).await {
            Ok((_, governing)) if !governing.contains(&lost) => Outcome::Discarded,
            Ok((_, governing)) => {
                // A prior target for this stream may have changed the ensemble
                // since listing, so probe its members the listing missed.
                let added: Vec<_> = governing
                    .into_iter()
                    .filter(reachable)
                    .filter(|keeper| !holders.contains(keeper))
                    .collect();
                views.extend(self.idleness(stream, &added).await);
                if !gone(&governing, &views) {
                    return (Outcome::Active, 0);
                }
                repair_stream(&*self.transport, &self.writer, &self.keepers, lost, stream).await
            }
            Err(error) => Outcome::Failed(format!("chain: {error}")),
        };
        let mut dropped = 0;
        if needs_cleanup(&outcome) && !copies.learners.is_empty() {
            if let Ok((authority, governing)) = self.writer.verified_authority(stream).await {
                for keeper in copies
                    .learners
                    .into_iter()
                    .filter(|id| !governing.contains(id))
                {
                    if self.discard(stream, keeper, authority.clone()).await == Some(true) {
                        dropped += 1;
                    }
                }
            }
        }
        (outcome, dropped)
    }

    /// The streams whose ensemble names `lost`, as listed by every reachable
    /// keeper (section 5.6, step 2).
    async fn affected(
        &self,
        lost: KeeperId,
        unavailable: &[KeeperId],
    ) -> (BTreeMap<StreamId, Copies>, Vec<KeeperId>) {
        let mut found: BTreeMap<StreamId, Copies> = BTreeMap::new();
        let mut incomplete = Vec::new();
        let mut keepers = self
            .keepers
            .iter()
            .copied()
            .filter(|keeper| *keeper != lost && !unavailable.contains(keeper));
        let mut pages = FuturesUnordered::new();
        for keeper in keepers.by_ref().take(self.concurrency.get()) {
            pages.push(self.list_page(keeper, lost, StreamId(0)));
        }
        while let Some((keeper, page)) = pages.next().await {
            if let Some(streams) = page {
                for (stream, ensemble) in &streams {
                    let copies = found.entry(*stream).or_default();
                    for holder in ensemble.iter().copied().chain([keeper]) {
                        if !copies.holders.contains(&holder) {
                            copies.holders.push(holder);
                        }
                    }
                    if !ensemble.contains(&keeper) && !copies.learners.contains(&keeper) {
                        copies.learners.push(keeper);
                    }
                }
                if streams.len() == LIST_MAX as usize {
                    let (after, _) = streams.last().expect("a full page has a cursor");
                    pages.push(self.list_page(keeper, lost, *after));
                    continue;
                }
            } else {
                incomplete.push(keeper);
            }
            if let Some(next) = keepers.next() {
                pages.push(self.list_page(next, lost, StreamId(0)));
            }
        }
        incomplete.sort_unstable();
        (found, incomplete)
    }

    async fn list_page(
        &self,
        keeper: KeeperId,
        member: KeeperId,
        cursor: StreamId,
    ) -> (KeeperId, Option<ListedCopies>) {
        let request = Request::List {
            cursor,
            member,
            max: LIST_MAX,
        };
        let reply =
            tokio::time::timeout(driver::RPC_TIMEOUT, self.transport.call(keeper, request)).await;
        let Ok(Ok(Reply::Listed { streams })) = reply else {
            return (keeper, None);
        };
        let mut after = cursor;
        let valid = streams.len() <= LIST_MAX as usize
            && streams.iter().all(|&(stream, ensemble)| {
                let valid = stream > after && ensemble.contains(&member);
                after = stream;
                valid
            });
        (keeper, valid.then_some(streams))
    }

    /// Each keeper of `keepers` that answers, and whether it reports `stream`
    /// idle for `idle_after`.
    async fn idleness(&self, stream: StreamId, keepers: &[KeeperId]) -> Vec<(KeeperId, bool)> {
        let idle_ms = u64::try_from(self.idle_after.as_millis()).unwrap_or(u64::MAX);
        join_all(keepers.iter().map(|&keeper| async move {
            check(&*self.transport, keeper, stream)
                .await
                .map(|view| (keeper, view.idle_ms >= idle_ms))
        }))
        .await
        .into_iter()
        .flatten()
        .collect()
    }

    /// One restoration pass over every keeper but `unavailable`: list the
    /// records each found damaged and restore each from another member.
    pub async fn restore_damaged(&self, unavailable: &[KeeperId]) -> Restorations {
        let mut report = Restorations::default();
        for &keeper in self.keepers.iter().filter(|keeper| !unavailable.contains(keeper)) {
            let mut cursor = StreamId(0);
            loop {
                let request = Request::Damaged {
                    cursor,
                    max: DAMAGED_MAX,
                };
                let reply = tokio::time::timeout(
                    driver::RPC_TIMEOUT,
                    self.transport.call(keeper, request),
                )
                .await;
                let Ok(Ok(Reply::Damaged { streams })) = reply else {
                    report.incomplete_listings.push(keeper);
                    break;
                };
                for (stream, positions) in &streams {
                    for &at in positions {
                        match self.restore(keeper, *stream, at, unavailable).await {
                            Ok(()) => report.restored += 1,
                            Err(why) => report.unrestored.push((keeper, *stream, at, why)),
                        }
                    }
                }
                match streams.last() {
                    Some((last, _)) if streams.len() >= DAMAGED_MAX as usize && *last > cursor => {
                        cursor = *last;
                    }
                    _ => break,
                }
            }
        }
        report
    }

    /// Restore the record at `at` on `keeper` from the first other member
    /// whose copy matches the record's certified leaf.
    async fn restore(
        &self,
        keeper: KeeperId,
        stream: StreamId,
        at: Lsn,
        unavailable: &[KeeperId],
    ) -> Result<(), String> {
        let leaf = self
            .writer
            .certified_leaf(stream, at)
            .await
            .map_err(|error| format!("leaf: {error}"))?;
        if leaf.timing.is_some() {
            // `Read` serves a timed original without the evidence its leaf covers.
            return Err("timed original".into());
        }
        let (_, governing) = self
            .writer
            .verified_authority(stream)
            .await
            .map_err(|error| format!("chain: {error}"))?;
        for peer in governing
            .into_iter()
            .filter(|peer| *peer != keeper && !unavailable.contains(peer))
        {
            let request = Request::Read {
                stream,
                from: at,
                max: 1,
                wait_ms: 0,
            };
            let reply =
                tokio::time::timeout(driver::RPC_TIMEOUT, self.transport.call(peer, request)).await;
            let Ok(Ok(Reply::Records { records, .. })) = reply else {
                continue;
            };
            let Some((_, record)) = records.into_iter().find(|(lsn, _)| *lsn == at) else {
                continue;
            };
            if <[u8; 32]>::from(Sha256::digest(&record)) != leaf.payload_sha256 {
                continue;
            }
            let request = Request::Restore { stream, at, record };
            return match tokio::time::timeout(
                driver::RPC_TIMEOUT,
                self.transport.call(keeper, request),
            )
            .await
            {
                Ok(Ok(Reply::Restored)) => Ok(()),
                Ok(Ok(reply)) => Err(format!("restore: {reply:?}")),
                Ok(Err(error)) => Err(format!("restore: {error:?}")),
                Err(_) => Err("restore: timed out".into()),
            };
        }
        Err("no member served a copy matching the certified leaf".into())
    }

    /// Use one discard lane per lost keeper and close it on the first unanswered
    /// discard. Streams waiting for this lane hold no repair slots.
    async fn discard_departures(
        &self,
        keeper: KeeperId,
        mut departures: mpsc::UnboundedReceiver<Departure>,
        slots: &Semaphore,
    ) -> usize {
        let mut dropped = 0;
        while let Some(Departure { stream, owner }) = departures.recv().await {
            let _owner = owner.lock().await;
            let _slot = slots.acquire().await.unwrap();
            let Ok((authority, governing)) = self.writer.verified_authority(stream).await else {
                continue;
            };
            if !governing.contains(&keeper) {
                match self.discard(stream, keeper, authority).await {
                    Some(true) => dropped += 1,
                    Some(false) => {}
                    None => break,
                }
            }
        }
        dropped
    }

    /// Send a verified exclusion (section 5.7). `None` means no reply.
    async fn discard(
        &self,
        stream: StreamId,
        keeper: KeeperId,
        authority: Authority,
    ) -> Option<bool> {
        let request = Request::Discard { stream, authority };
        match tokio::time::timeout(driver::RPC_TIMEOUT, self.transport.call(keeper, request)).await
        {
            Ok(Ok(reply)) => Some(matches!(reply, Reply::Discarded)),
            _ => None,
        }
    }
}

/// Whether `views` show the writer of a stream governed by `governing` gone:
/// no keeper that answered saw it act within `idle_after`, and a majority of
/// `governing` answered. A keeper that did not answer is no evidence. Every
/// commit reaches a majority, which overlaps this one, so a writer that
/// committed within `idle_after` keeps its stream whichever keepers the
/// repairer can reach.
fn gone(governing: &[KeeperId], views: &[(KeeperId, bool)]) -> bool {
    let idle = governing
        .iter()
        .filter(|member| views.iter().any(|(keeper, idle)| keeper == *member && *idle))
        .count();
    views.iter().all(|(_, idle)| *idle) && idle > governing.len() / 2
}

fn needs_cleanup(outcome: &Outcome) -> bool {
    matches!(
        outcome,
        Outcome::Reconfigured { .. } | Outcome::Discarded | Outcome::Degraded
    )
}

/// The highest epoch any reachable keeper of `keepers` promised for `stream`.
async fn promised(transport: &dyn Transport, keepers: &[KeeperId], stream: StreamId) -> Epoch {
    join_all(
        keepers
            .iter()
            .map(|&keeper| check(transport, keeper, stream)),
    )
    .await
    .iter()
    .flatten()
    .filter_map(|view| view.promised.as_ref().map(|(epoch, ..)| *epoch))
    .max()
    .unwrap_or(Epoch(0))
}

/// Seal one stream above every promise a reachable keeper reports, then
/// replace `lost` (section 5.6, step 4). It does not test idleness.
pub async fn repair_stream(
    transport: &dyn Transport,
    writer: &Writer,
    keepers: &[KeeperId],
    lost: KeeperId,
    stream: StreamId,
) -> Outcome {
    let managed = writer.verified_grant(stream).await.is_ok_and(|grant| grant.is_some());
    let mut floor = promised(transport, keepers, stream).await;
    let mut last = String::new();
    for _ in 0..ATTEMPTS {
        let Some(epoch) = floor.0.checked_add(1).map(Epoch) else {
            return Outcome::Failed("epoch space exhausted".into());
        };
        let settled = if managed {
            writer.stabilize(stream).await.map(|cut| cut.ballot())
        } else {
            writer.seal(stream, epoch).await.map(|_| epoch)
        };
        let epoch = match settled {
            Ok(ballot) => ballot,
            Err(JournalError::Fenced { current }) if current >= epoch => {
                // Another proposer holds a higher promise. Seal above it.
                last = format!("fenced by epoch {}", current.0);
                floor = current;
                continue;
            }
            Err(JournalError::Unavailable) => {
                // A keeper of an ensemble the stream's history names may hold
                // a higher promise; a fence reported by one keeper is no
                // definite refusal. Seal above every promise seen again.
                last = "seal: Unavailable".into();
                floor = floor.max(promised(transport, keepers, stream).await);
                continue;
            }
            Err(error) => return Outcome::Failed(format!("seal: {error}")),
        };
        return match writer.reconfigure_lost(stream, lost).await {
            Ok(Reconfiguration::Reconfigured) => Outcome::Reconfigured { epoch },
            Ok(Reconfiguration::Degraded) => Outcome::Degraded,
            Ok(Reconfiguration::Lost) => Outcome::Lost,
            Err(JournalError::Fenced { current }) => {
                last = format!("fenced by epoch {}", current.0);
                floor = current;
                continue;
            }
            Err(error) => Outcome::Failed(format!("reconfigure: {error}")),
        };
    }
    Outcome::Failed(last)
}

async fn check(
    transport: &dyn Transport,
    keeper: KeeperId,
    stream: StreamId,
) -> Option<StreamView> {
    let request = Request::Check {
        stream,
        epoch: Epoch(0),
    };
    match tokio::time::timeout(driver::RPC_TIMEOUT, transport.call(keeper, request)).await {
        Ok(Ok(Reply::Checked(view))) => Some(view),
        _ => None,
    }
}

pub(crate) mod decide;

mod assessment;
pub(crate) mod authority;
mod client;
mod custodian;
mod discovery;
#[cfg(test)]
pub(crate) mod mutation;
pub(crate) mod pass;
#[cfg(all(test, feature = "testing"))]
mod replay;
