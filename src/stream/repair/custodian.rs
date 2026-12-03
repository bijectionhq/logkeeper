//! The custodian: keeps every segment of its journal sealable when a keeper
//! is lost, retired or overloaded, by extending the affected logs away from
//! it under a `Custody` tenure (SPEC §5.3, §5.6, §8).
//!
//! It acts only on sweeps, one per keeper and cause, which the pool manager
//! hands it when an event happens (a loss, a `Retire`, a breach). It never
//! arms a timer per stream. Within a sweep it lists the affected segments
//! once, then moves them all at once, bounded by a concurrency limit and a
//! global extend rate, off the serving path.
//!
//! A custody claim is guarded by the segment's quiet interval, so a live
//! writer is never fenced: it answers `Active`, and the writer extends the
//! segment itself under its own tenure when its `due` sees the same cause.
//! Duplicated custodians fence each other through epochs; the loser skips.

use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures::{StreamExt, future::join_all, stream};
use journal_contract::JournalError;
use journal_history::{
    KeeperId,
    attest::RosterEntry,
    kernel::{Ballot, Guard, Tenure},
};
use parking_lot::Mutex;
use tokio::{sync::Mutex as AsyncMutex, time::Instant};
use tokio_util::sync::CancellationToken;

use crate::stream::{
    kwire::Transport,
    placement::SegmentStatus,
    writer::{Keepers, successor_genesis},
};

use super::{
    keepers::{self, Health},
    plan::{self, Candidate, Cause, Claim, Move, Probe, Sweep},
};

/// Limits on how fast the custodian moves segments.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pace {
    /// Segments worked on at once across all sweeps.
    pub(crate) concurrency: NonZeroUsize,
    /// Extends started per second across all sweeps.
    pub(crate) extends_per_sec: u32,
    /// A finished sweep for the same keeper and cause is not restarted
    /// sooner than this.
    pub(crate) resweep_after: Duration,
    /// A member silent this long is due (keeper-wide).
    pub(crate) silent_after: Duration,
}

/// What happened to one candidate segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Outcome {
    Moved,
    /// Nothing to do: terminal, ended, or already healthy.
    Settled,
    /// A writer or another custodian holds it.
    Held,
    Unreachable,
    Degraded,
    Failed,
}

/// Counters for the pool manager's metrics.
#[derive(Default)]
pub(crate) struct CustodyStats {
    pub(crate) moved: AtomicU64,
    pub(crate) held: AtomicU64,
    pub(crate) unreachable: AtomicU64,
    pub(crate) degraded: AtomicU64,
    pub(crate) failed: AtomicU64,
    pub(crate) sweeps_active: AtomicU64,
}

pub(crate) struct Custodian {
    transport: Arc<dyn Transport>,
    keepers: Arc<Keepers>,
    health: Arc<Health>,
    pace: Pace,
    /// Paces extend starts across every sweep.
    pacer: AsyncMutex<tokio::time::Interval>,
    slots: tokio::sync::Semaphore,
    active: Mutex<BTreeSet<Sweep>>,
    finished: Mutex<BTreeMap<Sweep, Instant>>,
    stop: CancellationToken,
    pub(crate) stats: CustodyStats,
}

impl Custodian {
    pub(crate) fn new(
        transport: Arc<dyn Transport>,
        keepers: Arc<Keepers>,
        health: Arc<Health>,
        pace: Pace,
        stop: CancellationToken,
    ) -> Arc<Self> {
        let period = Duration::from_secs(1) / pace.extends_per_sec.max(1);
        let mut pacer = tokio::time::interval(period);
        pacer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Arc::new(Self {
            transport,
            keepers,
            health,
            pace,
            pacer: AsyncMutex::new(pacer),
            slots: tokio::sync::Semaphore::new(pace.concurrency.get()),
            active: Mutex::default(),
            finished: Mutex::default(),
            stop,
            stats: CustodyStats::default(),
        })
    }

    /// Start `sweep` unless the same sweep is running or finished recently.
    /// Overload sweeps for one keeper replace each other: only the newest
    /// excess counts.
    pub(crate) fn submit(self: &Arc<Self>, sweep: Sweep) {
        {
            let mut active = self.active.lock();
            let same = |other: &Sweep| {
                other.keeper == sweep.keeper
                    && std::mem::discriminant(&other.cause) == std::mem::discriminant(&sweep.cause)
            };
            if active.iter().any(same) {
                return;
            }
            let recent = self.finished.lock().iter().any(|(other, at)| {
                same(other) && at.elapsed() < self.pace.resweep_after
            });
            if recent {
                return;
            }
            active.insert(sweep);
        }
        self.stats.sweeps_active.fetch_add(1, Ordering::Relaxed);
        let this = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = this.stop.cancelled() => {}
                _ = this.run(sweep) => {}
            }
            this.active.lock().remove(&sweep);
            let mut finished = this.finished.lock();
            finished.retain(|_, at| at.elapsed() < this.pace.resweep_after);
            finished.insert(sweep, Instant::now());
            this.stats.sweeps_active.fetch_sub(1, Ordering::Relaxed);
        });
    }

    async fn run(&self, sweep: Sweep) {
        let Ok((roster_end, roster)) = self.keepers.roster().await else {
            return;
        };
        // Who to ask for copies: every survivor for a loss or retirement
        // (each lists the copies whose ensemble names the keeper), the
        // keeper itself for an overload.
        let (listers, member): (Vec<KeeperId>, KeeperId) = match sweep.cause {
            Cause::Lost | Cause::Retired => (
                roster
                    .iter()
                    .map(|entry| entry.member.keeper)
                    .filter(|keeper| *keeper != sweep.keeper)
                    .collect(),
                sweep.keeper,
            ),
            Cause::Overloaded { .. } => (vec![sweep.keeper], KeeperId(0)),
        };
        let listings: BTreeMap<KeeperId, Vec<plan::Listed>> = stream::iter(listers)
            .map(|lister| async move {
                (lister, keepers::list(&*self.transport, lister, member).await)
            })
            .buffer_unordered(self.pace.concurrency.get())
            .filter_map(|(lister, listed)| async move { Some((lister, listed?)) })
            .collect()
            .await;
        let candidates = plan::candidates(sweep, &listings);
        let quota = plan::quota(sweep, candidates.len());
        if quota == 0 {
            return;
        }

        let roster = &roster;
        let moved = AtomicU64::new(0);
        let moved = &moved;
        stream::iter(candidates)
            .map(|candidate| async move {
                if moved.load(Ordering::Relaxed) >= quota as u64 {
                    return;
                }
                let _slot = self.slots.acquire().await.expect("the semaphore is never closed");
                self.pacer.lock().await.tick().await;
                let outcome = self.custody(sweep, &candidate, roster_end, roster).await;
                let counter = match outcome {
                    Outcome::Moved => {
                        moved.fetch_add(1, Ordering::Relaxed);
                        &self.stats.moved
                    }
                    Outcome::Settled => return,
                    Outcome::Held => &self.stats.held,
                    Outcome::Unreachable => &self.stats.unreachable,
                    Outcome::Degraded => &self.stats.degraded,
                    Outcome::Failed => &self.stats.failed,
                };
                counter.fetch_add(1, Ordering::Relaxed);
            })
            .buffer_unordered(self.pace.concurrency.get())
            .collect::<()>()
            .await;
    }

    /// Claim custody of the log `candidate.segment` belongs to, and extend
    /// its tail away from every due member at once.
    async fn custody(
        &self,
        sweep: Sweep,
        candidate: &Candidate,
        roster_end: journal_history::Lsn,
        roster: &[RosterEntry],
    ) -> Outcome {
        let transport = &*self.transport;
        let Some(genesis) = keepers::genesis(transport, &candidate.ask, candidate.segment).await else {
            return Outcome::Unreachable;
        };
        let log = genesis.log_id();
        let quiet_ms = genesis.params.quiet_ms;
        let probes: Vec<Probe> = join_all(
            candidate
                .ask
                .iter()
                .map(|&keeper| keepers::observe(transport, keeper, candidate.segment)),
        )
        .await;
        let epoch = match plan::claim(genesis.params.n, &probes, quiet_ms) {
            Claim::Terminal => return Outcome::Settled,
            Claim::Active => return Outcome::Held,
            Claim::Unreachable => return Outcome::Unreachable,
            Claim::Exhausted => return Outcome::Failed,
            Claim::At { epoch } => epoch,
        };
        let ballot = Ballot {
            epoch,
            identity: transport.identity_id(),
            proposal: uuid::Uuid::new_v4().as_u128(),
            tenure: Tenure::Custody,
        };
        let sealed = match self
            .keepers
            .chain_seal(log, ballot, Guard::Quiet { ms: quiet_ms })
            .await
        {
            Ok(sealed) => sealed,
            Err(JournalError::Fenced { .. } | JournalError::Active { .. }) => return Outcome::Held,
            Err(JournalError::Ended { .. }) => return Outcome::Settled,
            Err(_) => return Outcome::Unreachable,
        };

        // The tail may be a later segment than the candidate: judge it by
        // its own members.
        let tail = &sealed.tail;
        let tail_id = sealed.tail_id;
        let observed: BTreeMap<KeeperId, Probe> = join_all(tail.members.iter().map(|(member, _)| async move {
            (member.keeper, keepers::observe(transport, member.keeper, tail_id).await)
        }))
        .await
        .into_iter()
        .collect();
        let mut overloaded = self.health.overloaded();
        if matches!(sweep.cause, Cause::Overloaded { .. }) {
            overloaded.insert(sweep.keeper);
        }
        let silent_after_ms = u64::try_from(self.pace.silent_after.as_millis()).unwrap_or(u64::MAX);
        let status = SegmentStatus::assess(
            tail,
            roster,
            |keeper| match observed.get(&keeper) {
                Some(Probe::Live { .. }) => Some(true),
                Some(Probe::Absent) => Some(false),
                Some(Probe::Silent) | None => None,
            },
            |keeper| match sweep.cause {
                // The pool manager declared the keeper lost: it is due now.
                Cause::Lost if keeper == sweep.keeper => silent_after_ms,
                _ => self.health.silent_for_ms(keeper),
            },
            &overloaded,
            silent_after_ms,
        );
        // Never place onto a keeper that is overloaded or not answering.
        let exclude: Vec<KeeperId> = overloaded
            .iter()
            .copied()
            .chain(
                roster
                    .iter()
                    .map(|entry| entry.member.keeper)
                    .filter(|&keeper| self.health.silent_for_ms(keeper) > 0),
            )
            .collect();

        let outcome = match plan::after_seal(roster, log, tail, sealed.ended, &status, &exclude) {
            Move::Ended | Move::Healthy => Outcome::Settled,
            Move::NoMajority => Outcome::Unreachable,
            Move::Degraded => Outcome::Degraded,
            Move::Extend(members) => {
                let next = successor_genesis(
                    tail,
                    tail_id,
                    sealed.head,
                    ballot.epoch,
                    members,
                    roster_end,
                    tail.journal,
                    tail.writer_scope.clone(),
                    tail.reader_scope.clone(),
                    uuid::Uuid::new_v4().as_u128(),
                );
                match self.keepers.extend_to(log, ballot, next).await {
                    Ok(_) => Outcome::Moved,
                    Err(JournalError::Fenced { .. } | JournalError::Active { .. }) => Outcome::Held,
                    Err(_) => Outcome::Failed,
                }
            }
        };
        // A custody tenure holds nothing: release it so a waking writer's
        // unguarded claim finds no session to fence.
        let _ = self.keepers.release(log).await;
        outcome
    }
}
