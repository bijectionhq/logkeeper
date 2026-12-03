//! The Logkeeper reconciler: one loop, four classes (SPEC §5.11, OD-SP10).
//!
//! Each tick is **observe, then a pure plan, then a declared act set** (R5):
//!
//! 1. **Observe.** The verified roster (folded from the newest snapshot), the
//!    fleet's inventory (instances, hooks, capacity, pinned and running
//!    binaries, the reconciler replicas), and keeper-level facts: liveness,
//!    floors, and one listing per keeper that yields its live count, the
//!    other voters of its copies and its drill sample.
//! 2. **Plan.** [`plan::roster`], [`plan::deploy`] and [`plan::drill`], all
//!    pure. The roster plan also names the custody sweeps.
//! 3. **Act.** Each [`Act`] takes one token of its class's bucket and runs
//!    through the act port ([`Steward`]). An act without a token is skipped
//!    and planned again next tick. Custody sweeps run in the background
//!    (`custody`), one token per extend.
//!
//! It holds no state that safety reads: keeper silence, failed possession
//! checks, the last snapshot check and the last drill round are hints, lost
//! on restart at the cost of one more check. Replicas run without election;
//! every act is safe to duplicate (R9), and custody and drill work is
//! partitioned by `rank(segment, replicas)`.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use futures::{StreamExt, stream};
use journal_history::{KeeperId, Lsn, attest::RosterEntry};
use parking_lot::Mutex;

use crate::stream::placement::HostedState;

use super::{
    budget::Buckets,
    custody::Custody,
    fleet::{Fleet, Inventory},
    keepers,
    plan::{
        self, Act, Candidate, Class, DeployPolicy, DrillPolicy, KeeperFacts, Lifecycle, Policy, Purpose,
        View,
    },
    steward::{Outcome, Steward, Verdict},
};

/// Keepers probed at once while observing.
const PROBES: usize = 32;

/// The policies of the four classes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Settings {
    pub(crate) roster: Policy,
    pub(crate) deploy: DeployPolicy,
    pub(crate) drill: DrillPolicy,
    /// One drill round per period.
    pub(crate) drill_period: Duration,
}

/// The gauges after the latest tick.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Gauges {
    keepers: u64,
    lost: u64,
    draining: u64,
    overloaded: u64,
    launching: u64,
    live_segments: u64,
    behind: u64,
}

/// Per-class counters, indexed by `Class::ALL` order.
#[derive(Default)]
struct ClassStats {
    acts: [AtomicU64; 4],
    throttled: [AtomicU64; 4],
    failed: [AtomicU64; 4],
}

fn index(class: Class) -> usize {
    Class::ALL
        .iter()
        .position(|known| *known == class)
        .expect("every class is listed")
}

#[derive(Default)]
struct DrillStats {
    verified: AtomicU64,
    corrupt: AtomicU64,
    unavailable: AtomicU64,
    drilled: AtomicU64,
    skipped: AtomicU64,
    failed: AtomicU64,
}

pub(crate) struct Reconciler {
    steward: Arc<Steward>,
    custody: Arc<Custody>,
    fleet: Arc<dyn Fleet>,
    buckets: Buckets,
    settings: Settings,
    snapshot_checked: Mutex<Option<Lsn>>,
    drill_round: Mutex<Option<u64>>,
    gauges: Mutex<Gauges>,
    classes: ClassStats,
    drills: DrillStats,
}

impl Reconciler {
    pub(crate) fn new(
        steward: Arc<Steward>,
        custody: Arc<Custody>,
        fleet: Arc<dyn Fleet>,
        buckets: Buckets,
        settings: Settings,
    ) -> Self {
        Self {
            steward,
            custody,
            fleet,
            buckets,
            settings,
            snapshot_checked: Mutex::default(),
            drill_round: Mutex::default(),
            gauges: Mutex::default(),
            classes: ClassStats::default(),
            drills: DrillStats::default(),
        }
    }

    /// One reconciliation: observe, plan, act.
    pub(crate) async fn tick(&self) -> io::Result<()> {
        // ---- observe ----
        let (roster_end, roster) = self.steward.keepers().roster().await?;
        let inventory = self.fleet.inventory().await?;
        let round = drill_round(self.settings.drill_period);
        let drill_due = *self.drill_round.lock() != Some(round);
        let (view, samples) = self
            .observe(roster_end, &roster, &inventory, round, drill_due)
            .await;

        // ---- plan (pure) ----
        let partition = &inventory.partition;
        let roster_plan = plan::roster(&view, &self.settings.roster);
        let deploy = plan::deploy(&view, &self.settings.deploy, partition);
        let drills = if drill_due {
            *self.drill_round.lock() = Some(round);
            plan::drill(samples, &self.settings.drill, partition)
        } else {
            Vec::new()
        };

        let overloaded: BTreeSet<KeeperId> = view
            .keepers
            .iter()
            .filter(|(_, facts)| {
                facts.enrolled
                    && facts
                        .live_segments
                        .is_some_and(|live| live > self.settings.roster.segments_high)
            })
            .map(|(keeper, _)| *keeper)
            .collect();
        *self.gauges.lock() = gauges(&view, &self.settings.roster, overloaded.len());
        self.steward.health().set_overloaded(overloaded);

        // ---- act ----
        for act in roster_plan.acts {
            self.run(act, &inventory, roster_end, &roster).await;
        }
        for sweep in roster_plan.sweeps {
            self.custody.submit(sweep, partition.clone());
        }
        for act in deploy.into_iter().chain(drills) {
            self.run(act, &inventory, roster_end, &roster).await;
        }
        Ok(())
    }

    /// Run one act if its class has a token.
    async fn run(&self, act: Act, inventory: &Inventory, roster_end: Lsn, roster: &[RosterEntry]) {
        let class = act.class();
        let at = index(class);
        if !self.buckets.of(class).try_take() {
            self.classes.throttled[at].fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.classes.acts[at].fetch_add(1, Ordering::Relaxed);
        let result = match &act {
            Act::Snapshot => self
                .steward
                .snapshot(self.settings.roster.snapshot_every)
                .await
                .map(|_| *self.snapshot_checked.lock() = Some(roster_end)),
            Act::Extend { candidate, sweep } => {
                let outcome = self
                    .steward
                    .custody(candidate, Purpose::Repair(*sweep), roster_end, roster)
                    .await;
                self.custody.stats.count(outcome);
                Ok(())
            }
            Act::Verify { candidate } => {
                self.verify(candidate).await;
                Ok(())
            }
            Act::Drill { candidate } => {
                self.drill(candidate, roster_end, roster).await;
                Ok(())
            }
            _ => self.steward.act(&act, inventory).await,
        };
        if let Err(error) = result {
            self.classes.failed[at].fetch_add(1, Ordering::Relaxed);
            eprintln!("reconcile {} act failed {act:?}: {error}", class.name());
        }
    }

    async fn verify(&self, candidate: &Candidate) {
        let counter = match self.steward.verify(candidate).await {
            Verdict::Passed => &self.drills.verified,
            Verdict::Failed => {
                eprintln!("drill: the archive of segment {:032x} does not verify", candidate.segment.0);
                &self.drills.corrupt
            }
            Verdict::Unavailable => &self.drills.unavailable,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    async fn drill(&self, candidate: &Candidate, roster_end: Lsn, roster: &[RosterEntry]) {
        let outcome = self
            .steward
            .custody(candidate, Purpose::Drill, roster_end, roster)
            .await;
        let counter = match outcome {
            Outcome::Moved => &self.drills.drilled,
            Outcome::Settled | Outcome::Held => &self.drills.skipped,
            Outcome::Unreachable | Outcome::Degraded | Outcome::Failed => {
                eprintln!(
                    "drill: custody of segment {:032x} failed: {outcome:?}",
                    candidate.segment.0
                );
                &self.drills.failed
            }
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    async fn observe(
        &self,
        roster_end: Lsn,
        roster: &[RosterEntry],
        inventory: &Inventory,
        round: u64,
        drill_due: bool,
    ) -> (View, Vec<(u64, Candidate)>) {
        let enrolled: BTreeSet<KeeperId> = roster.iter().map(|entry| entry.member.keeper).collect();
        let known: BTreeSet<KeeperId> = enrolled
            .iter()
            .copied()
            .chain(inventory.instances.iter().filter_map(|fleet| fleet.instance.keeper))
            .collect();
        let health = self.steward.health();
        health.retain(&known);
        self.steward.forget_possession(&known);

        let transport = &**self.steward.transport();
        let sample_size = if drill_due { self.settings.drill.per_round } else { 0 };
        let observed: Vec<(KeeperId, KeeperFacts, Vec<(u64, Candidate)>)> = stream::iter(known)
            .map(|keeper| {
                let enrolled = enrolled.contains(&keeper);
                async move {
                    let mut facts = KeeperFacts {
                        enrolled,
                        possession_failed: self.steward.possession_failed(keeper),
                        ..KeeperFacts::default()
                    };
                    let mut samples = Vec::new();
                    if !keepers::ping(transport, keeper).await {
                        health.unanswered(keeper);
                        facts.silent_for_ms = health.silent_for_ms(keeper);
                        return (keeper, facts, samples);
                    }
                    health.answered(keeper);
                    facts.answering_for_ms = health.answering_for_ms(keeper);
                    if let Some(listed) = keepers::list(transport, keeper, KeeperId(0)).await {
                        let live = || listed.iter().filter(|copy| copy.live);
                        facts.live_segments = Some(live().count() as u64);
                        facts.peers = Some(
                            live()
                                .flat_map(|copy| copy.ensemble.iter().copied())
                                .filter(|peer| *peer != keeper)
                                .collect(),
                        );
                        if sample_size > 0 {
                            samples = plan::sample(round, keeper, &listed, sample_size);
                        }
                        if !enrolled {
                            facts.hosted = Some(
                                listed
                                    .iter()
                                    .map(|copy| {
                                        if copy.live {
                                            HostedState::Live { forgettable: false }
                                        } else {
                                            HostedState::Gone
                                        }
                                    })
                                    .collect(),
                            );
                        }
                    }
                    if !enrolled {
                        facts.create_floor = keepers::raise_floor(transport, keeper, Lsn(0)).await;
                    }
                    (keeper, facts, samples)
                }
            })
            .buffer_unordered(PROBES)
            .collect()
            .await;

        let mut keepers = BTreeMap::new();
        let mut samples = Vec::new();
        for (keeper, facts, sampled) in observed {
            keepers.insert(keeper, facts);
            samples.extend(sampled);
        }
        let view = View {
            roster_end,
            instances: inventory
                .instances
                .iter()
                .map(|fleet| fleet.instance.clone())
                .collect(),
            keepers,
            zones: inventory.zones.clone(),
            target: inventory.target.clone(),
            snapshot_checked: *self.snapshot_checked.lock(),
        };
        (view, samples)
    }

    /// The Prometheus text of every class.
    pub(crate) fn render(&self) -> String {
        let gauges = *self.gauges.lock();
        let custody = &self.custody.stats;
        let drills = &self.drills;
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        let mut out = String::new();
        for (name, kind, help, value) in [
            ("logkeeper_roster_keepers", "gauge", "Keepers the roster names.", gauges.keepers),
            ("logkeeper_roster_keepers_lost", "gauge", "Enrolled keepers silent past silent_after.", gauges.lost),
            ("logkeeper_roster_keepers_draining", "gauge", "Retired keepers still holding live copies.", gauges.draining),
            ("logkeeper_roster_keepers_overloaded", "gauge", "Keepers above their high watermark.", gauges.overloaded),
            ("logkeeper_roster_keepers_launching", "gauge", "Instances waiting on the launch hook.", gauges.launching),
            ("logkeeper_roster_live_segments", "gauge", "Live segment copies across the pool.", gauges.live_segments),
            ("logkeeper_custody_sweeps_active", "gauge", "Custody sweeps in progress.", load(&custody.sweeps_active)),
            ("logkeeper_custody_extends_total", "counter", "Logs the custody class extended away from a due member.", load(&custody.moved)),
            ("logkeeper_custody_held_total", "counter", "Candidates left to their holder, an addressee or another replica.", load(&custody.held)),
            ("logkeeper_custody_unreachable_total", "counter", "Candidates without a reachable majority.", load(&custody.unreachable)),
            ("logkeeper_custody_degraded_total", "counter", "Candidates with no roster ensemble under the zone cap.", load(&custody.degraded)),
            ("logkeeper_custody_failed_total", "counter", "Candidates whose extend failed.", load(&custody.failed)),
            ("logkeeper_deploy_keepers_behind", "gauge", "Serving keepers not running the target binary.", gauges.behind),
            ("logkeeper_drill_verified_total", "counter", "Archive drills that verified.", load(&drills.verified)),
            ("logkeeper_drill_corrupt_total", "counter", "Archive drills that found bytes that do not verify.", load(&drills.corrupt)),
            ("logkeeper_drill_unavailable_total", "counter", "Archive drills that could not read the archive or the keepers.", load(&drills.unavailable)),
            ("logkeeper_drill_extends_total", "counter", "Seal-and-extend drills completed on idle logs.", load(&drills.drilled)),
            ("logkeeper_drill_skipped_total", "counter", "Drill candidates that were not released, or already terminal.", load(&drills.skipped)),
            ("logkeeper_drill_failed_total", "counter", "Seal-and-extend drills that could not claim, place or extend.", load(&drills.failed)),
        ] {
            out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {value}\n"));
        }
        for (name, help, counters) in [
            ("logkeeper_reconcile_acts_total", "Acts run, per class.", &self.classes.acts),
            ("logkeeper_reconcile_throttled_total", "Acts skipped for want of a token, per class.", &self.classes.throttled),
            ("logkeeper_reconcile_failed_total", "Acts that returned an error, per class.", &self.classes.failed),
        ] {
            out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} counter\n"));
            for class in Class::ALL {
                out.push_str(&format!(
                    "{name}{{class=\"{}\"}} {}\n",
                    class.name(),
                    load(&counters[index(class)])
                ));
            }
        }
        out
    }
}

/// The drill round of the current wall-clock time. A clock error only moves
/// a drill earlier or later.
fn drill_round(period: Duration) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    now / period.as_secs().max(1)
}

fn gauges(view: &View, policy: &Policy, overloaded: usize) -> Gauges {
    let enrolled = || view.keepers.values().filter(|facts| facts.enrolled);
    Gauges {
        keepers: enrolled().count() as u64,
        lost: enrolled()
            .filter(|facts| facts.silent_for_ms >= policy.silent_after_ms)
            .count() as u64,
        draining: view
            .keepers
            .values()
            .filter(|facts| {
                !facts.enrolled
                    && facts.hosted.as_ref().is_some_and(|hosted| {
                        hosted.iter().any(|state| matches!(state, HostedState::Live { .. }))
                    })
            })
            .count() as u64,
        overloaded: overloaded as u64,
        launching: view
            .instances
            .iter()
            .filter(|instance| instance.lifecycle == Lifecycle::Launching)
            .count() as u64,
        live_segments: view.keepers.values().filter_map(|facts| facts.live_segments).sum(),
        behind: plan::behind(view),
    }
}
