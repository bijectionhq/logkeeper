//! Writer-driven reconfiguration (`writer-driven-endgame.md`, section 5).
//!
//! A live writer replaces a member under its sealed epoch, and the history
//! hand-over is part of the change: the spare joins with the verified
//! authority, catches up as a learner while appends keep committing on the
//! survivors, and signs an admission once it holds the whole assigned tail.
//! The barrier holds new admissions for that one round trip, the
//! `Reconfigure` link goes in at the assigned tail, and it commits on a
//! majority of both the outgoing and the incoming ensemble. There is no fence,
//! no new epoch and no seeding step. A key rotation is the same change with
//! the member's keeper kept and its new roster key.

use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    time::Duration,
};

use journal_contract::{Epoch, JournalError, Lsn, Result, StreamId};
use journal_history::{Authority, LinkKind, Member, Roster, Statement};
use tokio::time::Instant;

use super::{
    Io, KeeperId, Reply, Request, Stream, Writer, append::Active, authority::Known,
    head::check_keeper, recovery::fetch_run,
};
use crate::stream::{
    placement,
    proposer::{
        append::APPEND_RECORDS,
        driver::RPC_TIMEOUT,
        head::writer_tail,
        reconfigure::{CatchUp, LEAVES_PER_SYNC},
    },
    wire::{self, Leaf, Link, LinkIndex, Share, Transport as _},
};

/// How long a member's lane may stay unresponsive while it has entries to
/// take before the writer replaces the member.
pub(super) const LANE_TIMEOUT: Duration = Duration::from_secs(5);

/// Spares one replacement of a lost member tries before it gives up.
const SPARES: usize = 3;

struct HealthyMove {
    roster: Roster,
    copy_through: Lsn,
}

/// How a writer's replacement of a lost member ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reconfiguration {
    /// The lost member's slot now names a spare, or no longer names the
    /// lost keeper.
    Reconfigured,
    /// No roster keeper qualifies as a spare. The stream commits on its two
    /// surviving members.
    Degraded,
    /// A second member of the governing ensemble is lost too, so the stream
    /// lost a majority (section 9).
    Lost,
}

/// Reconfigurations by outcome since the writer started: the counter
/// `logkeeper_reconfigurations_total{outcome}` (section 12.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reconfigurations {
    pub reconfigured: u64,
    pub degraded: u64,
    pub lost: u64,
    pub failed: u64,
}

/// A writer's reconfiguration and certification figures (section 12.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriterStats {
    pub reconfigurations: Reconfigurations,
    pub reconfigurations_in_progress: u64,
    /// Streams whose last replacement found no spare.
    pub degraded_streams: u64,
    /// Streams whose last replacement found a second member lost.
    pub lost_streams: u64,
    /// Barriers raised: each held new admissions for about one round trip.
    pub barrier_stalls: u64,
    /// The most records any open stream's head runs ahead of its newest
    /// certified head.
    pub certification_lag: u64,
}

impl WriterStats {
    /// The `logkeeper_reconfigurations_total` family in Prometheus text.
    pub fn render(&self) -> String {
        let counts = self.reconfigurations;
        let mut out = String::from(
            "# HELP logkeeper_reconfigurations_total Ensemble changes by outcome.\n\
             # TYPE logkeeper_reconfigurations_total counter\n",
        );
        for (outcome, count) in [
            ("reconfigured", counts.reconfigured),
            ("degraded", counts.degraded),
            ("lost", counts.lost),
            ("failed", counts.failed),
        ] {
            out.push_str(&format!(
                "logkeeper_reconfigurations_total{{outcome=\"{outcome}\"}} {count}\n"
            ));
        }
        out
    }
}

#[derive(Default)]
pub(super) struct Stats {
    counts: parking_lot::Mutex<Reconfigurations>,
    in_progress: std::sync::atomic::AtomicU64,
    stalls: std::sync::atomic::AtomicU64,
    /// Streams whose last replacement ended degraded or lost.
    unhealthy: parking_lot::Mutex<std::collections::HashMap<StreamId, Reconfiguration>>,
}

impl Writer {
    /// Reconfiguration counters and certification lag (section 12.3).
    pub fn stats(&self) -> WriterStats {
        use std::sync::atomic::Ordering::Relaxed;
        let unhealthy = self.stats.unhealthy.lock();
        let count = |outcome| unhealthy.values().filter(|seen| **seen == outcome).count() as u64;
        let streams: Vec<Arc<Stream>> = self.streams.lock().values().cloned().collect();
        let certification_lag = streams
            .iter()
            .filter_map(|stream| {
                let active = stream.active.lock().clone()?;
                let certified = self
                    .io
                    .transport
                    .head(stream.id)
                    .and_then(|certificate| certificate.statement.head().map(|head| head.size))
                    .unwrap_or(0);
                Some(active.head().0.saturating_sub(certified))
            })
            .max()
            .unwrap_or(0);
        WriterStats {
            reconfigurations: *self.stats.counts.lock(),
            reconfigurations_in_progress: self.stats.in_progress.load(Relaxed),
            degraded_streams: count(Reconfiguration::Degraded),
            lost_streams: count(Reconfiguration::Lost),
            barrier_stalls: self.stats.stalls.load(Relaxed),
            certification_lag,
        }
    }

    /// Record how a replacement of one of `stream`'s members ended. A
    /// committed change counts where it commits.
    fn outcome(&self, stream: StreamId, outcome: Reconfiguration) {
        {
            let mut counts = self.stats.counts.lock();
            match outcome {
                Reconfiguration::Reconfigured => {}
                Reconfiguration::Degraded => counts.degraded += 1,
                Reconfiguration::Lost => counts.lost += 1,
            }
        }
        let mut unhealthy = self.stats.unhealthy.lock();
        match outcome {
            Reconfiguration::Reconfigured => unhealthy.remove(&stream),
            outcome => unhealthy.insert(stream, outcome),
        };
    }

    /// How long a member's lane may stay unresponsive with entries to take
    /// before this writer replaces the member. Default 5 s.
    pub fn with_lane_timeout(mut self, timeout: Duration) -> Self {
        let io = Io {
            transport: self.io.transport.clone(),
            proposal: self.io.proposal,
            append_records: self.io.append_records,
            lane_timeout: timeout,
        };
        self.io = Arc::new(io);
        self
    }

    /// Replace the member in `slot` of `stream`'s governing ensemble with
    /// `spare`, a roster keeper, under this writer's sealed epoch. With
    /// `spare` equal to the member it rotates the member's key to its roster
    /// key. Appends keep committing throughout, and none in flight reports
    /// `Fenced` or `Unavailable` because of the change. Returns once the
    /// `Reconfigure` link committed on both ensembles. A writer without an
    /// open epoch for the stream gets `Unavailable`; the repairer seals an
    /// idle stream first.
    pub async fn reconfigure(&self, stream: StreamId, slot: usize, spare: KeeperId) -> Result<()> {
        let stream = self.stream(stream).await?;
        let active = self.open(&stream)?;
        self.refresh_journal().await;
        reconfigure(self, &stream, &active, slot, spare).await
    }

    /// Move one replica of a healthy data stream under this writer's open
    /// epoch. `loads` is a fresh count of assigned stream replicas by keeper,
    /// including explicit zeroes for empty keepers. The move must narrow the
    /// load gap and leave three distinct zones.
    ///
    /// `max_copy_records` bounds historical positions through the admission
    /// tail, including positions with only a retained leaf. Catch-up has a
    /// five-second deadline before proposal. One healthy move per writer
    /// (including clones) may run at a time. Returns false when no move
    /// qualifies or another operation holds the placement lock. An error
    /// after proposal can leave a link for the usual recovery path to settle.
    pub async fn rebalance(
        &self,
        stream: StreamId,
        epoch: Epoch,
        loads: BTreeMap<KeeperId, u64>,
        max_copy_records: u64,
    ) -> Result<bool> {
        if stream == self.anchor.stream() {
            return Ok(false);
        }
        let stream = self
            .streams
            .lock()
            .get(&stream)
            .cloned()
            .ok_or(JournalError::Unavailable)?;
        let active = self.active(&stream, epoch)?;
        let Ok(permit) = self.rebalancing.clone().try_lock_owned() else {
            return Ok(false);
        };
        let writer = self.clone();
        // Finish or clean up the change even if the caller stops waiting.
        tokio::spawn(async move {
            let _permit = permit;
            let Ok(_one) = active.reconfiguring.try_write() else {
                return Ok(false);
            };
            writer.refresh_journal().await;
            let max = Lsn(max_copy_records);
            let tip = active.tip().index;
            let (ensemble, lanes) = {
                let state = active.state.lock();
                let proposer = &state.proposer;
                if proposer.closed() {
                    return Err(JournalError::Unavailable);
                }
                if proposer.assigned() > max || proposer.tip() != tip {
                    return Ok(false);
                }
                (proposer.governing(), proposer.keepers())
            };
            let members = members(&stream, &active).ok_or(JournalError::Unavailable)?;
            let roster = writer.roster();
            let Some((slot, spare)) = placement::rebalance(&roster, members, &loads, &lanes) else {
                return Ok(false);
            };
            let id = stream.id;
            futures::future::try_join_all(ensemble.map(|keeper| {
                let io = &active.io;
                async move {
                    let view = check_keeper(io, id, keeper, epoch).await?;
                    writer_tail(view, epoch, io.transport.identity(), io.proposal)
                }
            }))
            .await?;
            let planned = HealthyMove {
                roster,
                copy_through: max,
            };
            counted_change(&writer, &stream, &active, slot, spare, Some(&planned)).await
        })
        .await
        .map_err(|_| JournalError::Unavailable)?
    }

    /// Replace `lost`, a member of `stream`'s governing ensemble, with a spare
    /// from the verified roster (section 5.3): in its zone first, else in a
    /// zone neither survivor uses. A spare that fails before its admission
    /// gives way to the next one.
    pub async fn reconfigure_lost(
        &self,
        stream: StreamId,
        lost: KeeperId,
    ) -> Result<Reconfiguration> {
        let stream = self.stream(stream).await?;
        let active = self.open(&stream)?;
        let ensemble = active.state.lock().proposer.governing();
        let Some(slot) = ensemble.iter().position(|keeper| *keeper == lost) else {
            return Ok(Reconfiguration::Reconfigured);
        };
        // The change commits on a majority of the outgoing ensemble, which
        // with `lost` gone is both survivors.
        for survivor in ensemble.into_iter().filter(|keeper| *keeper != lost) {
            let check = Request::Check {
                stream: stream.id,
                epoch: active.epoch,
            };
            if let Err(JournalError::Unavailable) = self.io.call(survivor, check).await {
                self.outcome(stream.id, Reconfiguration::Lost);
                return Ok(Reconfiguration::Lost);
            }
        }
        self.refresh_journal().await;
        let mut unavailable = Vec::new();
        for _ in 0..SPARES {
            let spare = {
                let roster = self.roster();
                placement::spare(roster.iter(), stream.id, ensemble, lost, &unavailable)
            };
            let Some(spare) = spare else {
                self.outcome(stream.id, Reconfiguration::Degraded);
                return Ok(Reconfiguration::Degraded);
            };
            let result = {
                let _one = active.reconfiguring.write().await;
                if active.state.lock().proposer.governing()[slot] != lost {
                    return Ok(Reconfiguration::Reconfigured);
                }
                counted_change(self, &stream, &active, slot, spare, None).await
            };
            match result {
                Ok(_) => {
                    self.outcome(stream.id, Reconfiguration::Reconfigured);
                    return Ok(Reconfiguration::Reconfigured);
                }
                Err(error @ (JournalError::Fenced { .. } | JournalError::Deleted)) => {
                    return Err(error);
                }
                Err(_) if active.closed() => return Err(JournalError::Unavailable),
                Err(_) => unavailable.push(spare),
            }
        }
        Err(JournalError::Unavailable)
    }

    /// Enroll `member` in zone `zone`, or rotate its keys, with a link in the
    /// journal stream (section 4.1). A writer without an open epoch on the
    /// journal stream first seals it at the promised epoch plus one.
    pub async fn enroll(&self, member: Member, zone: String) -> Result<()> {
        self.journal_link(LinkKind::Enroll { member, zone }).await
    }

    /// Remove `keeper` from the roster with a link in the journal stream
    /// (section 4.1), sealing it first as [`Writer::enroll`] does.
    pub async fn retire(&self, keeper: KeeperId) -> Result<()> {
        self.journal_link(LinkKind::Retire { keeper }).await
    }

    /// `stream`'s verified authority with the ensemble its newest certified
    /// link names, read from the keepers now: what a `Join` or a `Discard`
    /// (section 5.7) carries.
    pub async fn verified_authority(&self, stream: StreamId) -> Result<(Authority, [KeeperId; 3])> {
        let known = self.chain_of(stream).await?;
        let ensemble = known.ensemble;
        Ok((authority_of(self, stream, known)?, ensemble))
    }

    /// The ensemble that governs `stream`'s next entry, as this writer knows it.
    pub async fn ensemble(&self, stream: StreamId) -> Result<[KeeperId; 3]> {
        Ok(self.stream(stream).await?.ensemble())
    }

    async fn journal_link(&self, kind: LinkKind) -> Result<()> {
        let stream = self.stream(self.anchor.stream()).await?;
        let active = match self.open(&stream) {
            Ok(active) => active,
            Err(_) => {
                let epoch = Epoch(self.promised(&stream).await?.0 + 1);
                self.seal_stream(&stream, epoch).await?;
                self.open(&stream)?
            }
        };
        let epoch = active.epoch;
        let _one = active.reconfiguring.write().await;
        let tip = active
            .chain()
            .last()
            .cloned()
            .ok_or(JournalError::Unavailable)?;
        let link = {
            let mut state = active.state.lock();
            let link = Link {
                stream: stream.id,
                index: LinkIndex(tip.index.0 + 1),
                previous: tip.digest(),
                epoch,
                at: state.proposer.assigned(),
                kind,
            };
            self.io.transport.propose(stream.id, link.clone());
            state.proposer.append_link(link.clone())?;
            link
        };
        active.wake();
        settle(&stream, &active, &link).await?;
        deliver(&active, &link).await;
        self.refresh_journal().await;
        Ok(())
    }

    /// The open epoch of `stream`.
    fn open(&self, stream: &Stream) -> Result<Arc<Active>> {
        stream
            .active
            .lock()
            .clone()
            .filter(|active| !active.closed())
            .ok_or(JournalError::Unavailable)
    }

    /// A handle that keeps none of the writer's streams alive.
    fn downgrade(&self) -> WeakWriter {
        WeakWriter {
            writer: Writer {
                streams: Arc::default(),
                ..self.clone()
            },
            streams: Arc::downgrade(&self.streams),
        }
    }

    /// Watch `active`'s lanes for as long as it is `stream`'s open epoch:
    /// replace a member whose lane stayed unresponsive with entries to take
    /// for `lane_timeout`, that lost the stream, or that the roster retired,
    /// and rotate a member whose chain key differs from its roster key
    /// (section 5.2).
    pub(super) fn watch(&self, stream: &Arc<Stream>, active: &Arc<Active>) {
        let writer = self.downgrade();
        let (id, active) = (stream.id, Arc::downgrade(active));
        let timeout = self.io.lane_timeout;
        tokio::spawn(async move {
            let tick = (timeout / 4).max(Duration::from_millis(10));
            loop {
                // End with the epoch: the task holds the writer's transport,
                // so it must not outlive the last handle by a tick.
                let Some(mut change) = active.upgrade().map(|active| active.subscribe()) else {
                    return;
                };
                let closed = async { while change.changed().await.is_ok() {} };
                tokio::select! {
                    () = tokio::time::sleep(tick) => {}
                    () = closed => return,
                }
                let Some(writer) = writer.upgrade() else {
                    return;
                };
                let Some(current) = active.upgrade().filter(|active| !active.closed()) else {
                    return;
                };
                if current.grant.lock().is_some_and(|grant| !grant.holds(journal_history::grant_identity(current.io.transport.identity(), current.io.proposal))) {
                    continue;
                }
                let Some(stream) = writer.streams.lock().get(&id).cloned() else {
                    return;
                };
                if !stream
                    .active
                    .lock()
                    .as_ref()
                    .is_some_and(|open| Arc::ptr_eq(open, &current))
                {
                    return;
                }
                writer.refresh_journal().await;
                let change = writer.due(&stream, &current, timeout);
                drop(current);
                match change {
                    Some(Due::Lost(lost)) => {
                        let _ = writer.reconfigure_lost(id, lost).await;
                    }
                    Some(Due::Rotate(slot, keeper)) => {
                        let _ = writer.reconfigure(id, slot, keeper).await;
                    }
                    None => {}
                }
            }
        });
    }

    /// The change `active`'s lanes call for, if any.
    fn due(&self, stream: &Stream, active: &Active, timeout: Duration) -> Option<Due> {
        let roster = self.roster();
        let members = members(stream, active)?;
        let now = Instant::now();
        let state = active.state.lock();
        let ensemble = state.proposer.governing();
        let lost: Vec<KeeperId> = ensemble
            .into_iter()
            .filter(|keeper| {
                let Some((behind, refused)) = state.proposer.lane_status(*keeper) else {
                    return false;
                };
                let silent = state
                    .progress
                    .get(keeper)
                    .is_some_and(|since| now.duration_since(*since) >= timeout);
                refused || (behind && silent) || roster.get(*keeper).is_none()
            })
            .collect();
        if let [lost] = lost.as_slice() {
            return Some(Due::Lost(*lost));
        }
        if !lost.is_empty() {
            return Some(Due::Lost(lost[0]));
        }
        members.iter().enumerate().find_map(|(slot, member)| {
            let enrolled = roster.get(member.keeper)?;
            (enrolled.member != *member).then_some(Due::Rotate(slot, member.keeper))
        })
    }
}

enum Due {
    Lost(KeeperId),
    Rotate(usize, KeeperId),
}

/// A writer whose stream map is held weakly, for background tasks.
struct WeakWriter {
    writer: Writer,
    streams: Weak<parking_lot::Mutex<std::collections::HashMap<StreamId, Arc<Stream>>>>,
}

impl WeakWriter {
    fn upgrade(&self) -> Option<Writer> {
        Some(Writer {
            streams: self.streams.upgrade()?,
            ..self.writer.clone()
        })
    }
}

/// The members of `active`'s governing ensemble with their keys: the
/// genesis members, then each `Reconfigure` link of the epoch's chain.
pub(super) fn members(stream: &Stream, active: &Active) -> Option<[Member; 3]> {
    let mut members = stream.chain.as_ref()?.at(LinkIndex(0))?.ensemble;
    for link in active.chain() {
        if let LinkKind::Reconfigure { slot, member, .. } = &link.kind {
            *members.get_mut(usize::from(*slot))? = *member;
        }
    }
    Some(members)
}

/// Change one member and count the outcome.
async fn reconfigure(
    writer: &Writer,
    stream: &Arc<Stream>,
    active: &Arc<Active>,
    slot: usize,
    spare: KeeperId,
) -> Result<()> {
    let _one = active.reconfiguring.write().await;
    counted_change(writer, stream, active, slot, spare, None)
        .await
        .map(drop)
}

async fn counted_change(
    writer: &Writer,
    stream: &Arc<Stream>,
    active: &Arc<Active>,
    slot: usize,
    spare: KeeperId,
    planned: Option<&HealthyMove>,
) -> Result<bool> {
    use std::sync::atomic::Ordering::Relaxed;
    writer.stats.in_progress.fetch_add(1, Relaxed);
    let result = change(writer, stream, active, slot, spare, planned).await;
    writer.stats.in_progress.fetch_sub(1, Relaxed);
    let mut counts = writer.stats.counts.lock();
    match result {
        Ok(true) => counts.reconfigured += 1,
        Ok(false) => {}
        Err(_) => counts.failed += 1,
    }
    result
}

/// Change one member. Returns whether a link committed: a member already
/// at its roster key needs none.
async fn change(
    writer: &Writer,
    stream: &Arc<Stream>,
    active: &Arc<Active>,
    slot: usize,
    spare: KeeperId,
    planned: Option<&HealthyMove>,
) -> Result<bool> {
    if active.closed() {
        return Err(JournalError::Unavailable);
    }
    let members = members(stream, active).ok_or(JournalError::Unavailable)?;
    let current = *members.get(slot).ok_or(JournalError::Unavailable)?;
    let roster = writer.roster();
    if planned.is_some_and(|planned| roster != planned.roster) {
        return Ok(false);
    }
    let member = roster
        .get(spare)
        .map(|enrolled| enrolled.member)
        .ok_or(JournalError::Unavailable)?;
    let rotation = spare == current.keeper;
    if member == current {
        return Ok(false);
    }
    if !rotation && members.iter().any(|member| member.keeper == spare) {
        return Err(JournalError::Unavailable);
    }
    let mut proposed = members;
    proposed[slot] = member;
    if !writer.preserves_failure_domains(members, proposed)? {
        return Err(JournalError::Unavailable);
    }
    let learner = if rotation {
        None
    } else {
        join(writer, stream, spare).await?;
        if planned.is_some_and(|planned| writer.roster() != planned.roster) {
            return Ok(false);
        }
        Some(active.add_learner(spare, planned.map(|planned| planned.copy_through)))
    };
    let admitting = barrier(writer, active, slot, member, planned);
    let admitted = if planned.is_some() {
        tokio::time::timeout(RPC_TIMEOUT, admitting)
            .await
            .unwrap_or(Err(JournalError::Unavailable))
    } else {
        admitting.await
    };
    let link = match admitted {
        Ok(link) => link,
        Err(error) => {
            if let Some(lane) = learner {
                if planned.is_some() {
                    lane.abort();
                    let _ = lane.await;
                }
                active.state.lock().proposer.drop_learner(spare);
            }
            active.wake();
            return Err(error);
        }
    };
    settle(stream, active, &link).await?;
    let ensemble = {
        let mut state = active.state.lock();
        state.proposer.retire();
        state.proposer.governing()
    };
    *stream.ensemble.lock() = ensemble;
    active.wake();
    deliver(active, &link).await;
    Ok(true)
}

/// Wait until `link` committed and a publication covering it reached a
/// majority of the ensembles around it, then record it as committed.
pub(super) async fn settle(stream: &Stream, active: &Active, link: &Link) -> Result<()> {
    let mut change = active.subscribe();
    loop {
        let settled = active.state.lock().proposer.link_settled(link.index);
        if let Some(settled) = settled {
            // The records after an uncommitted link wait for it, and a lane
            // that holds them has nothing more to send, so no reply would
            // ever settle them at this epoch (section 5.4).
            if let Err(JournalError::Fenced { .. }) = settled {
                stream.abandon(active);
            }
            settled?;
            break;
        }
        change
            .changed()
            .await
            .map_err(|_| JournalError::Unavailable)?;
    }
    active.committed(link.clone());
    stream.committed(link);
    Ok(())
}

/// Deliver `link`'s certificate to the governing ensemble at once, so that
/// keepers serve it certified. Keepers that send no shares leave it
/// uncertified, and the lanes' trailing publications deliver it later.
async fn deliver(active: &Active, link: &Link) {
    let deadline = Instant::now() + RPC_TIMEOUT;
    let mut change = active.subscribe();
    while !active
        .io
        .transport
        .certified_links(active.stream)
        .iter()
        .any(|certified| certified.link == *link)
    {
        if tokio::time::timeout_at(deadline, change.changed())
            .await
            .is_err()
        {
            return;
        }
    }
    let (ensemble, head, chain_head) = {
        let state = active.state.lock();
        let head = state.proposer.head();
        (
            state.proposer.governing(),
            head,
            state.proposer.cut_link(head),
        )
    };
    futures::future::join_all(ensemble.map(|keeper| {
        active
            .io
            .publish(keeper, active.stream, active.epoch, head, chain_head)
    }))
    .await;
}

/// Send `spare` the stream's verified authority, so that it keeps a learner
/// copy (section 5.3, step 2).
async fn join(writer: &Writer, stream: &Stream, spare: KeeperId) -> Result<()> {
    let authority = authority(writer, stream.id).await?;
    match writer
        .io
        .call(
            spare,
            Request::Join {
                stream: stream.id,
                authority,
            },
        )
        .await?
    {
        Reply::Joined => Ok(()),
        _ => Err(JournalError::Unavailable),
    }
}

/// The stream's verified authority: its genesis and the certified links
/// every member keeps a share of. The journal stream's links are journal links.
async fn authority(writer: &Writer, stream: StreamId) -> Result<Authority> {
    authority_of(writer, stream, writer.chain_of(stream).await?)
}

fn authority_of(writer: &Writer, stream: StreamId, known: Known) -> Result<Authority> {
    if stream == writer.anchor.stream() {
        Ok(Authority {
            journal: known.certified,
            genesis: known.genesis,
            links: Vec::new(),
        })
    } else {
        Ok(Authority {
            journal: writer.roster_prefix(&known.genesis)?,
            genesis: known.genesis,
            links: known.certified,
        })
    }
}

/// Hold new admissions once the joiner is within one append run of the
/// assigned tail, take its admission when it holds that tail, and append the
/// `Reconfigure` link there (section 5.3, step 4). A joiner that makes no
/// progress for `RPC_TIMEOUT` lifts the barrier with no link.
async fn barrier(
    writer: &Writer,
    active: &Arc<Active>,
    slot: usize,
    member: Member,
    planned: Option<&HealthyMove>,
) -> Result<Link> {
    let keeper = member.keeper;
    let mut counted = false;
    let mut change = active.subscribe();
    let mut probed: Option<Lsn> = None;
    loop {
        let tip = active
            .chain()
            .last()
            .cloned()
            .ok_or(JournalError::Unavailable)?;
        let (assigned, ready) = {
            let mut state = active.state.lock();
            if state.proposer.closed()
                || planned.is_some_and(|planned| state.proposer.assigned() > planned.copy_through)
            {
                return Err(JournalError::Unavailable);
            }
            let run = active.io.append_records.max(1).min(APPEND_RECORDS);
            let holding = state.proposer.hold(keeper, run);
            if holding && !counted {
                counted = true;
                writer
                    .stats
                    .stalls
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let ready = holding && state.proposer.holds_tail(keeper) && state.proposer.may_link();
            (state.proposer.assigned(), ready)
        };
        let statement = Statement::Admission {
            previous: tip.digest(),
            member,
        };
        if ready {
            let admission = active
                .state
                .lock()
                .admissions
                .get(&keeper)
                .filter(|(tail, share)| {
                    *tail == assigned && share.verify(&statement, &member.key).is_ok()
                })
                .map(|(_, share)| share.clone());
            let admission = match admission {
                Some(admission) => Some(admission),
                None if probed != Some(assigned) => {
                    probed = Some(assigned);
                    probe(active, keeper, assigned)
                        .await
                        .filter(|share| share.verify(&statement, &member.key).is_ok())
                }
                None => None,
            };
            if let Some(admission) = admission {
                if planned.is_some_and(|planned| writer.roster() != planned.roster) {
                    return Err(JournalError::Unavailable);
                }
                let link = Link {
                    stream: active.stream,
                    index: LinkIndex(tip.index.0 + 1),
                    previous: tip.digest(),
                    epoch: active.epoch,
                    at: assigned,
                    kind: LinkKind::Reconfigure {
                        slot: u8::try_from(slot).map_err(|_| JournalError::Unavailable)?,
                        member,
                        admission,
                    },
                };
                active.io.transport.propose(active.stream, link.clone());
                let appended = active.state.lock().proposer.append_link(link.clone());
                active.wake();
                match appended {
                    Ok(()) => return Ok(link),
                    Err(error) => return Err(error),
                }
            }
        }
        let (stalled, failed) = {
            let state = active.state.lock();
            let stalled = state
                .progress
                .get(&keeper)
                .is_none_or(|since| since.elapsed() >= RPC_TIMEOUT);
            (stalled, state.proposer.lane_failed(keeper))
        };
        if stalled {
            return Err(JournalError::Unavailable);
        }
        if failed {
            // Retry the joiner's lane after a pause; appends retry it too.
            tokio::time::sleep(Duration::from_millis(20)).await;
            active.retry_lanes();
            continue;
        }
        let _ = tokio::time::timeout(RPC_TIMEOUT / 10, change.changed()).await;
    }
}

/// Ask `keeper` for its admission over the assigned tail with an empty append.
async fn probe(active: &Active, keeper: KeeperId, assigned: Lsn) -> Option<Share> {
    let (head, chain_head) = {
        let state = active.state.lock();
        let head = state.proposer.head();
        (head, state.proposer.cut_link(head))
    };
    let request = Request::Append {
        stream: active.stream,
        epoch: active.epoch,
        at: Lsn(assigned.0 + 1),
        entries: Vec::new(),
        head,
        chain_head,
        certified: None,
    };
    match active.io.call(keeper, request).await {
        Ok(Reply::Appended {
            tail, admission, ..
        }) if tail == assigned => admission,
        _ => None,
    }
}

/// Sync `keeper`, a learner, from `floor` through the committed `head` with
/// the committed links through `chain` (section 5.3, step 3). Returns its
/// tail and the admission share its completing reply carried.
pub(super) async fn catch_up(
    active: &Active,
    keeper: KeeperId,
    retained: wire::Retained,
    head: Lsn,
    chain: LinkIndex,
) -> Result<(Lsn, Option<Share>)> {
    let floor = retained.floor;
    let io = &active.io;
    let election = active.recovery.election();
    let reply = tokio::time::timeout(
        RPC_TIMEOUT,
        wire::Transport::call(&*io.transport, keeper, election.seal_request_at(chain)),
    )
    .await
    .unwrap_or(Err(wire::TransportError::TimedOut));
    let view = election.sealed(reply)?;
    if view.synced == Some(active.epoch) {
        // A completing Sync whose reply was lost: only this proposal syncs at
        // this epoch, so the copy is this catch-up's.
        return Ok((view.tail, None));
    }
    let links: Vec<Link> = active
        .chain()
        .into_iter()
        .filter(|link| link.index <= chain)
        .collect();
    let mut plan = CatchUp::new(
        active.stream,
        active.epoch,
        retained,
        head,
        links,
        view.chain_head,
        view.head,
    );
    let leaves = if floor.0 > 1 {
        leaves_below(active, keeper, floor).await?
    } else {
        Vec::new()
    };
    // The leaves ride in order, the last page on the completing chunk, which
    // installs them under the certified head the learner holds.
    let mut pages: Vec<Vec<Leaf>> = leaves
        .chunks(LEAVES_PER_SYNC)
        .map(<[Leaf]>::to_vec)
        .collect();
    let mut last = pages.pop();
    for page in pages {
        synced(io, keeper, plan.leaves(page)).await?;
        active.progressed(keeper);
    }
    loop {
        let records = if plan.done() {
            Vec::new()
        } else {
            records_from(active, keeper, plan.next(), head).await?
        };
        let fits = Lsn(plan.next().0 + records.len() as u64) > head;
        let leaves = if fits {
            last.take().unwrap_or_default()
        } else {
            Vec::new()
        };
        let request = plan.chunk(records, leaves);
        let (tail, admission) = synced(io, keeper, request).await?;
        active.progressed(keeper);
        if plan.done() {
            if tail != head {
                return Err(JournalError::Unavailable);
            }
            return Ok((tail, admission));
        }
    }
}

/// Send one catch-up chunk.
async fn synced(io: &Io, keeper: KeeperId, request: Request) -> Result<(Lsn, Option<Share>)> {
    match io.call(keeper, request).await? {
        Reply::Synced {
            tail, admission, ..
        } => Ok((tail, admission)),
        _ => Err(JournalError::Unavailable),
    }
}

/// One page of committed records from `from` through `head`, from a lane
/// that holds them.
async fn records_from(
    active: &Active,
    target: KeeperId,
    from: Lsn,
    head: Lsn,
) -> Result<Vec<crate::stream::timed::Entry>> {
    let limit = (head.0 - from.0 + 1).min(APPEND_RECORDS as u64) as usize;
    let sources = active.state.lock().proposer.recover(from, target, limit)?;
    for (source, max) in sources {
        if let Ok(mut records) =
            fetch_run(&active.io, source, active.stream, active.epoch, from, max).await
        {
            records.truncate((head.0 - from.0 + 1) as usize);
            return Ok(records);
        }
    }
    Err(JournalError::Unavailable)
}

/// The leaves below `floor`, from a member that holds them.
async fn leaves_below(active: &Active, target: KeeperId, floor: Lsn) -> Result<Vec<Leaf>> {
    let sources = active.state.lock().proposer.governing();
    'source: for source in sources.into_iter().filter(|source| *source != target) {
        let mut leaves: Vec<Leaf> = Vec::new();
        while (leaves.len() as u64) + 1 < floor.0 {
            let from = Lsn(leaves.len() as u64 + 1);
            let Ok(Reply::Leaves { leaves: page }) = active
                .io
                .call(
                    source,
                    Request::Leaves {
                        stream: active.stream,
                        from,
                        max: u32::try_from(floor.0 - from.0).unwrap_or(u32::MAX),
                    },
                )
                .await
            else {
                continue 'source;
            };
            if page.is_empty() || page[0].at != from {
                continue 'source;
            }
            leaves.extend(page);
        }
        leaves.truncate((floor.0 - 1) as usize);
        return Ok(leaves);
    }
    Err(JournalError::Unavailable)
}
