//! The custody class: keeps every segment of the journal sealable when a
//! keeper is lost, retired or overloaded (SPEC §5.11 steps 3 and 4).
//!
//! It acts only on sweeps, one per keeper and cause, which the roster class
//! hands it when an event happens (a loss, a `Retire`, a breach). It never
//! arms a timer per stream. Each sweep is the class's own observe, plan, act:
//!
//! 1. **Observe.** Every surviving keeper enumerates, locally, its own copies
//!    whose ensemble names the keeper (`List{member}`), bounded by its quota.
//! 2. **Plan.** [`plan::candidates`] merges the listings, keeps the segments
//!    this replica owns (`rank(segment, replicas)`), and orders them;
//!    [`plan::quota`] says how many must move.
//! 3. **Act.** Each candidate is one call of the class's act port,
//!    `Steward::custody`, paced by the class's token bucket behind live
//!    segments: steward `claim(Custody)` → scope-preserving `extend` →
//!    `release(None)`. Duplicate: a second claim fences the first; the loser
//!    retries later (liveness only). Work is partitioned by
//!    `rank(segment, replicas)`.
//!
//! A live writer is never fenced: its tenure is neither released nor quiet,
//! so the keepers refuse the claim `Active`, and the holder extends its own
//! segment when its `due` sees the same cause. Duplicate replicas fence each
//! other through epochs; the loser counts the candidate as held.

use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures::{StreamExt, stream};
use journal_history::KeeperId;
use parking_lot::Mutex;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{
    budget::Bucket,
    keepers,
    plan::{self, Cause, Partition, Purpose, Sweep},
    steward::{Outcome, Steward},
};

/// Limits on how custody runs, beside its token bucket.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pace {
    /// Logs worked on at once across all sweeps.
    pub(crate) concurrency: NonZeroUsize,
    /// A finished sweep for the same keeper and cause is not restarted
    /// sooner than this.
    pub(crate) resweep_after: Duration,
}

/// Counters for the metrics, shared with the drill class's custody drills.
#[derive(Default)]
pub(crate) struct CustodyStats {
    pub(crate) moved: AtomicU64,
    pub(crate) held: AtomicU64,
    pub(crate) unreachable: AtomicU64,
    pub(crate) degraded: AtomicU64,
    pub(crate) failed: AtomicU64,
    pub(crate) sweeps_active: AtomicU64,
}

impl CustodyStats {
    pub(crate) fn count(&self, outcome: Outcome) {
        let counter = match outcome {
            Outcome::Moved => &self.moved,
            Outcome::Settled => return,
            Outcome::Held => &self.held,
            Outcome::Unreachable => &self.unreachable,
            Outcome::Degraded => &self.degraded,
            Outcome::Failed => &self.failed,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) struct Custody {
    steward: Arc<Steward>,
    bucket: Arc<Bucket>,
    pace: Pace,
    slots: tokio::sync::Semaphore,
    active: Mutex<BTreeSet<Sweep>>,
    finished: Mutex<BTreeMap<Sweep, Instant>>,
    stop: CancellationToken,
    pub(crate) stats: CustodyStats,
}

impl Custody {
    pub(crate) fn new(
        steward: Arc<Steward>,
        bucket: Arc<Bucket>,
        pace: Pace,
        stop: CancellationToken,
    ) -> Arc<Self> {
        Arc::new(Self {
            steward,
            bucket,
            pace,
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
    pub(crate) fn submit(self: &Arc<Self>, sweep: Sweep, partition: Partition) {
        {
            let mut active = self.active.lock();
            let same = |other: &Sweep| {
                other.keeper == sweep.keeper
                    && std::mem::discriminant(&other.cause) == std::mem::discriminant(&sweep.cause)
            };
            if active.iter().any(same) {
                return;
            }
            let recent = self
                .finished
                .lock()
                .iter()
                .any(|(other, at)| same(other) && at.elapsed() < self.pace.resweep_after);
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
                _ = this.run(sweep, &partition) => {}
            }
            this.active.lock().remove(&sweep);
            let mut finished = this.finished.lock();
            finished.retain(|_, at| at.elapsed() < this.pace.resweep_after);
            finished.insert(sweep, Instant::now());
            this.stats.sweeps_active.fetch_sub(1, Ordering::Relaxed);
        });
    }

    async fn run(&self, sweep: Sweep, partition: &Partition) {
        let steward = &*self.steward;
        let Ok((roster_end, roster)) = steward.keepers().roster().await else {
            return;
        };
        // Observe: every survivor enumerates its copies naming the keeper
        // for a loss or retirement; the keeper itself for an overload.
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
        let transport = &**steward.transport();
        let listings: BTreeMap<KeeperId, Vec<plan::Listed>> = stream::iter(listers)
            .map(|lister| async move { (lister, keepers::list(transport, lister, member).await) })
            .buffer_unordered(self.pace.concurrency.get())
            .filter_map(|(lister, listed)| async move { Some((lister, listed?)) })
            .collect()
            .await;

        // Plan.
        let candidates = plan::candidates(sweep, &listings, partition);
        let quota = plan::quota(sweep, candidates.len());
        if quota == 0 {
            return;
        }

        // Act: one token per extend.
        let roster = &roster;
        let moved = AtomicU64::new(0);
        let moved = &moved;
        stream::iter(candidates)
            .map(|candidate| async move {
                if moved.load(Ordering::Relaxed) >= quota as u64 {
                    return;
                }
                let _slot = self.slots.acquire().await.expect("the semaphore is never closed");
                self.bucket.take().await;
                let outcome = steward
                    .custody(&candidate, Purpose::Repair(sweep), roster_end, roster)
                    .await;
                if outcome == Outcome::Moved {
                    moved.fetch_add(1, Ordering::Relaxed);
                }
                self.stats.count(outcome);
            })
            .buffer_unordered(self.pace.concurrency.get())
            .collect::<()>()
            .await;
    }
}
