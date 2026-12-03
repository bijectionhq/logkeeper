//! The pool manager shell: one per journal (SPEC §5.6, annex 2 §2.9).
//!
//! Each tick it gathers the roster, the fleet's instances and keeper-level
//! facts, asks [`plan::plan`] what to do, and executes the actions:
//!
//! 1. **Join.** A launching keeper is registered in discovery (a hint), its
//!    possession of its keys is checked, `Enroll` is appended, and the launch
//!    hook completes. No staged routes and no slot cap.
//! 2. **Leave.** A keeper chosen for scale-in, or terminated by its group, is
//!    retired: `Retire` is appended, its `create_floor` is raised past it,
//!    the custodian extends every affected segment away, and once `drained`
//!    holds the instance is released.
//! 3. **Loss.** A keeper silent past `silent_after` is retired and swept at
//!    once, then replaced by a new identity.
//! 4. **Breach.** A keeper over its high watermark sheds segments down to its
//!    low watermark. Nothing else ever moves a segment: adding a keeper moves
//!    nothing.
//!
//! It is stateless across ticks apart from keeper silence and the set of
//! keepers whose possession check failed, both hints. Duplicated managers
//! are safe: roster changes are idempotent journal appends and custody
//! claims fence each other.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{Arc, atomic::Ordering},
};

use futures::{StreamExt, stream};
use journal_history::{
    KeeperId, Lsn,
    attest::{RosterEntry, RosterRecord},
};
use parking_lot::Mutex;

use crate::stream::{
    journal::kernel::enrolled as enrollment,
    kwire::Transport,
    placement::HostedState,
    writer::Keepers,
};

use super::{
    custodian::Custodian,
    fleet::{Fleet, FleetAction, Inventory, keeper_name},
    keepers::{self, Health},
    plan::{self, Action, KeeperFacts, Policy, PoolView},
};

/// Keepers probed at once while gathering a tick's facts.
const PROBES: usize = 32;

/// The pool's gauges after the latest tick.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Gauges {
    pub(crate) keepers: u64,
    pub(crate) lost: u64,
    pub(crate) draining: u64,
    pub(crate) overloaded: u64,
    pub(crate) launching: u64,
    pub(crate) live_segments: u64,
}

pub(crate) struct PoolManager {
    pub(crate) transport: Arc<dyn Transport>,
    pub(crate) keepers: Arc<Keepers>,
    pub(crate) fleet: Arc<dyn Fleet>,
    pub(crate) custodian: Arc<Custodian>,
    pub(crate) health: Arc<Health>,
    pub(crate) policy: Policy,
    possession_failed: Mutex<BTreeSet<KeeperId>>,
    gauges: Mutex<Gauges>,
}

impl PoolManager {
    pub(crate) fn new(
        transport: Arc<dyn Transport>,
        keepers: Arc<Keepers>,
        fleet: Arc<dyn Fleet>,
        custodian: Arc<Custodian>,
        health: Arc<Health>,
        policy: Policy,
    ) -> Self {
        Self {
            transport,
            keepers,
            fleet,
            custodian,
            health,
            policy,
            possession_failed: Mutex::default(),
            gauges: Mutex::default(),
        }
    }

    /// One reconciliation: gather, plan, act.
    pub(crate) async fn tick(&self) -> io::Result<()> {
        let (roster_end, roster) = self.keepers.roster().await?;
        let inventory = self.fleet.inventory().await?;
        let view = self.gather(roster_end, &roster, &inventory).await;

        let overloaded: BTreeSet<KeeperId> = view
            .keepers
            .iter()
            .filter(|(_, facts)| {
                facts.enrolled && facts.live_segments.is_some_and(|live| live > self.policy.segments_high)
            })
            .map(|(keeper, _)| *keeper)
            .collect();
        *self.gauges.lock() = gauges(&view, &self.policy, overloaded.len());
        self.health.set_overloaded(overloaded);

        for action in plan::plan(&view, &self.policy) {
            if let Err(error) = self.execute(&action, &inventory).await {
                eprintln!("pool action failed {action:?}: {error}");
            }
        }
        Ok(())
    }

    async fn gather(&self, roster_end: Lsn, roster: &[RosterEntry], inventory: &Inventory) -> PoolView {
        let enrolled: BTreeSet<KeeperId> = roster.iter().map(|entry| entry.member.keeper).collect();
        let known: BTreeSet<KeeperId> = enrolled
            .iter()
            .copied()
            .chain(inventory.instances.iter().filter_map(|fleet| fleet.instance.keeper))
            .collect();
        self.health.retain(&known);
        self.possession_failed.lock().retain(|keeper| known.contains(keeper));

        let transport = &*self.transport;
        let keepers: BTreeMap<KeeperId, KeeperFacts> = stream::iter(known)
            .map(|keeper| {
                let enrolled = enrolled.contains(&keeper);
                async move {
                    let mut facts = KeeperFacts {
                        enrolled,
                        possession_failed: self.possession_failed.lock().contains(&keeper),
                        ..KeeperFacts::default()
                    };
                    if !keepers::ping(transport, keeper).await {
                        self.health.unanswered(keeper);
                        facts.silent_for_ms = self.health.silent_for_ms(keeper);
                        return (keeper, facts);
                    }
                    self.health.answered(keeper);
                    if let Some(listed) = keepers::list(transport, keeper, KeeperId(0)).await {
                        facts.live_segments = Some(listed.iter().filter(|copy| copy.live).count() as u64);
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
                    (keeper, facts)
                }
            })
            .buffer_unordered(PROBES)
            .collect()
            .await;

        PoolView {
            roster_end,
            instances: inventory
                .instances
                .iter()
                .map(|fleet| fleet.instance.clone())
                .collect(),
            keepers,
            zones: inventory.zones.clone(),
        }
    }

    async fn execute(&self, action: &Action, inventory: &Inventory) -> io::Result<()> {
        let transport = &*self.transport;
        match action {
            Action::Register { instance, keeper } => {
                let address = inventory
                    .instances
                    .iter()
                    .find(|fleet| &fleet.instance.id == instance)
                    .and_then(|fleet| fleet.address.clone())
                    .ok_or_else(|| io::Error::other("the instance has no address yet"))?;
                self.fleet
                    .act(FleetAction::Register {
                        keeper: keeper_name(*keeper),
                        address,
                    })
                    .await
            }
            Action::Enroll { keeper } => match enrollment(transport, *keeper).await {
                Ok(entry) => self
                    .keepers
                    .change_roster(RosterRecord::Enroll(entry))
                    .await
                    .map(drop),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::InvalidData | io::ErrorKind::PermissionDenied
                    ) =>
                {
                    self.possession_failed.lock().insert(*keeper);
                    Err(error)
                }
                Err(error) => Err(error),
            },
            Action::CompleteLaunch { instance } => {
                self.fleet
                    .act(FleetAction::CompleteLaunch {
                        instance: instance.clone(),
                        proceed: true,
                    })
                    .await
            }
            Action::AbandonLaunch { instance } => {
                self.fleet
                    .act(FleetAction::CompleteLaunch {
                        instance: instance.clone(),
                        proceed: false,
                    })
                    .await
            }
            Action::Retire { keeper } => {
                let at = self
                    .keepers
                    .change_roster(RosterRecord::Retire(*keeper))
                    .await?;
                // Best effort: the plan raises it again until it holds.
                keepers::raise_floor(transport, *keeper, at).await;
                Ok(())
            }
            Action::RaiseFloor { keeper, to } => keepers::raise_floor(transport, *keeper, *to)
                .await
                .map(drop)
                .ok_or_else(|| io::Error::other("the keeper did not raise its floor")),
            Action::Sweep(sweep) => {
                self.custodian.submit(*sweep);
                Ok(())
            }
            Action::Forget { keeper } => {
                let listed = keepers::list(transport, *keeper, KeeperId(0))
                    .await
                    .ok_or_else(|| io::Error::other("the keeper's listing did not complete"))?;
                stream::iter(listed.into_iter().filter(|copy| copy.live))
                    .for_each_concurrent(PROBES, |copy| async move {
                        keepers::forget(transport, *keeper, copy.segment).await;
                    })
                    .await;
                Ok(())
            }
            Action::Heartbeat { instance } => {
                self.fleet
                    .act(FleetAction::Heartbeat {
                        instance: instance.clone(),
                    })
                    .await
            }
            Action::Terminate { instance, replace } => {
                self.fleet
                    .act(FleetAction::Terminate {
                        instance: instance.clone(),
                        replace: *replace,
                    })
                    .await
            }
            Action::CompleteTerminate { instance } => {
                self.fleet
                    .act(FleetAction::CompleteTerminate {
                        instance: instance.clone(),
                    })
                    .await
            }
            Action::Deregister { keeper } => {
                self.fleet
                    .act(FleetAction::Deregister {
                        keeper: keeper_name(*keeper),
                    })
                    .await
            }
            Action::SetDesired { zone, desired } => {
                self.fleet
                    .act(FleetAction::SetDesired {
                        zone: zone.clone(),
                        desired: *desired,
                    })
                    .await
            }
        }
    }

    /// The Prometheus text of the pool and its custodian.
    pub(crate) fn render(&self) -> String {
        let gauges = *self.gauges.lock();
        let stats = &self.custodian.stats;
        let mut out = String::new();
        for (name, kind, help, value) in [
            ("logkeeper_pool_keepers", "gauge", "Keepers the roster names.", gauges.keepers),
            ("logkeeper_pool_keepers_lost", "gauge", "Enrolled keepers silent past silent_after.", gauges.lost),
            ("logkeeper_pool_keepers_draining", "gauge", "Retired keepers still holding live copies.", gauges.draining),
            ("logkeeper_pool_keepers_overloaded", "gauge", "Keepers above their high watermark.", gauges.overloaded),
            ("logkeeper_pool_keepers_launching", "gauge", "Instances waiting on the launch hook.", gauges.launching),
            ("logkeeper_pool_live_segments", "gauge", "Live segment copies across the pool.", gauges.live_segments),
            ("logkeeper_custody_sweeps_active", "gauge", "Custodian sweeps in progress.", stats.sweeps_active.load(Ordering::Relaxed)),
            ("logkeeper_custody_extends_total", "counter", "Segments the custodian extended away from a due member.", stats.moved.load(Ordering::Relaxed)),
            ("logkeeper_custody_held_total", "counter", "Candidates left to their live writer or another custodian.", stats.held.load(Ordering::Relaxed)),
            ("logkeeper_custody_unreachable_total", "counter", "Candidates without a reachable majority.", stats.unreachable.load(Ordering::Relaxed)),
            ("logkeeper_custody_degraded_total", "counter", "Candidates with no roster ensemble under the zone cap.", stats.degraded.load(Ordering::Relaxed)),
            ("logkeeper_custody_failed_total", "counter", "Candidates whose extend failed.", stats.failed.load(Ordering::Relaxed)),
        ] {
            out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {value}\n"));
        }
        out
    }
}

fn gauges(view: &PoolView, policy: &Policy, overloaded: usize) -> Gauges {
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
                    && facts
                        .hosted
                        .as_ref()
                        .is_some_and(|hosted| hosted.iter().any(|state| matches!(state, HostedState::Live { .. })))
            })
            .count() as u64,
        overloaded: overloaded as u64,
        launching: view
            .instances
            .iter()
            .filter(|instance| instance.lifecycle == plan::Lifecycle::Launching)
            .count() as u64,
        live_segments: view.keepers.values().filter_map(|facts| facts.live_segments).sum(),
    }
}
