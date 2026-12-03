//! The reconciler's view of the machines: keeper instances, their lifecycle
//! hooks, per-zone capacity, service discovery, pinned and running keeper
//! binaries, and the reconciler's own replicas.
//!
//! The reconciler never talks to a cloud API itself. [`CommandFleet`] runs
//! one configured executable (`deploy/reconcile/fleet.sh` on AWS) with three
//! verbs:
//!
//! - `inventory`: print one JSON object, [`Inventory`];
//! - `wait SECONDS`: return when a lifecycle notice arrives or after the
//!   timeout, whichever is first (on AWS: an SQS long poll);
//! - `act JSON`: perform one [`FleetAction`].
//!
//! Every action is idempotent. A failed action is retried by the next tick.

use std::{collections::BTreeMap, io, path::PathBuf, process::Command, time::Duration};

use journal_contract::BoxFuture;
use journal_history::KeeperId;
use serde::{Deserialize, Serialize};

use super::plan::{Instance, Lifecycle, Partition, ZoneCapacity};

/// One machine of the journal's keeper pool.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FleetInstance {
    pub(crate) instance: Instance,
    /// Its private address, `HOST:PORT`, once it has one.
    pub(crate) address: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Inventory {
    pub(crate) instances: Vec<FleetInstance>,
    pub(crate) zones: BTreeMap<String, ZoneCapacity>,
    /// The keeper binary the owner wants everywhere (deploy class).
    pub(crate) target: Option<String>,
    /// The running reconciler replicas of this scope, and this one.
    pub(crate) partition: Partition,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum FleetAction {
    /// Publish `keeper`'s address under its UUID in service discovery.
    Register { keeper: String, address: String },
    Deregister { keeper: String },
    /// Complete the launch hook: `proceed = false` abandons the launch.
    CompleteLaunch { instance: String, proceed: bool },
    /// Keep the terminate hook waiting.
    Heartbeat { instance: String },
    /// Terminate an instance the roster class drained; `replace` keeps the
    /// desired capacity so the group launches a new identity.
    Terminate { instance: String, replace: bool },
    CompleteTerminate { instance: String },
    SetDesired { zone: String, desired: u32 },
    /// Pin the keeper binary of one instance; its host supervisor restarts
    /// the keeper in place when the pin differs from what it runs.
    Pin { instance: String, version: String },
}

pub(crate) trait Fleet: Send + Sync {
    fn inventory(&self) -> BoxFuture<'_, io::Result<Inventory>>;
    fn wait(&self, max: Duration) -> BoxFuture<'_, io::Result<()>>;
    fn act(&self, action: FleetAction) -> BoxFuture<'_, io::Result<()>>;
}

pub(crate) fn keeper_name(keeper: KeeperId) -> String {
    uuid::Uuid::from_u128(keeper.0).to_string()
}

/// A fleet driven by an external program.
pub(crate) struct CommandFleet {
    program: PathBuf,
}

impl CommandFleet {
    pub(crate) fn new(program: PathBuf) -> Self {
        Self { program }
    }

    fn run(&self, args: Vec<String>) -> BoxFuture<'_, io::Result<Vec<u8>>> {
        let program = self.program.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let output = Command::new(&program).args(&args).output()?;
                if !output.status.success() {
                    return Err(io::Error::other(format!(
                        "{} {}: {}",
                        program.display(),
                        args.first().map_or("", String::as_str),
                        String::from_utf8_lossy(&output.stderr).trim()
                    )));
                }
                Ok(output.stdout)
            })
            .await
            .map_err(io::Error::other)?
        })
    }
}

#[derive(Deserialize)]
struct RawInventory {
    instances: Vec<RawInstance>,
    zones: BTreeMap<String, RawZone>,
    #[serde(default)]
    target: Option<String>,
    /// This replica's id (on ECS, its task ARN).
    #[serde(default)]
    me: Option<String>,
    #[serde(default)]
    reconcilers: Vec<String>,
}

#[derive(Deserialize)]
struct RawInstance {
    id: String,
    zone: String,
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    keeper: Option<String>,
    /// The Auto Scaling lifecycle state, e.g. `Pending:Wait`, `InService`,
    /// `Terminating:Wait`.
    lifecycle: String,
    #[serde(default)]
    pinned: Option<String>,
    #[serde(default)]
    running: Option<String>,
}

#[derive(Deserialize)]
struct RawZone {
    desired: u32,
    running: u32,
}

fn lifecycle(state: &str) -> Option<Lifecycle> {
    match state.split(':').next()? {
        "Pending" => Some(Lifecycle::Launching),
        "InService" => Some(Lifecycle::InService),
        "Terminating" => Some(Lifecycle::Terminating),
        // Standby, detaching, warmed pools and terminated instances hold no
        // hook the reconciler completes; leave them out.
        _ => None,
    }
}

fn parse_inventory(bytes: &[u8]) -> io::Result<Inventory> {
    let raw: RawInventory = serde_json::from_slice(bytes)?;
    let instances = raw
        .instances
        .into_iter()
        .filter_map(|raw| {
            let lifecycle = lifecycle(&raw.lifecycle)?;
            let keeper = match raw.keeper.as_deref() {
                None | Some("") => None,
                Some(text) => Some(KeeperId(uuid::Uuid::parse_str(text).ok()?.as_u128())),
            };
            Some(FleetInstance {
                instance: Instance {
                    id: raw.id,
                    zone: raw.zone,
                    keeper,
                    lifecycle,
                    pinned: raw.pinned.filter(|value| !value.is_empty()),
                    running: raw.running.filter(|value| !value.is_empty()),
                },
                address: raw.address,
            })
        })
        .collect();
    let zones = raw
        .zones
        .into_iter()
        .map(|(zone, capacity)| {
            (
                zone,
                ZoneCapacity {
                    desired: capacity.desired,
                    running: capacity.running,
                },
            )
        })
        .collect();
    Ok(Inventory {
        instances,
        zones,
        target: raw.target.filter(|value| !value.is_empty()),
        partition: Partition {
            me: raw.me.filter(|value| !value.is_empty()),
            replicas: raw.reconcilers.into_iter().filter(|value| !value.is_empty()).collect(),
        },
    })
}

impl Fleet for CommandFleet {
    fn inventory(&self) -> BoxFuture<'_, io::Result<Inventory>> {
        Box::pin(async move { parse_inventory(&self.run(vec!["inventory".into()]).await?) })
    }

    fn wait(&self, max: Duration) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move {
            self.run(vec!["wait".into(), max.as_secs().max(1).to_string()])
                .await
                .map(drop)
        })
    }

    fn act(&self, action: FleetAction) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move {
            let json = serde_json::to_string(&action)?;
            self.run(vec!["act".into(), json]).await.map(drop)
        })
    }
}
