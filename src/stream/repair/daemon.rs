//! `logkeeper reconcile`: the Logkeeper reconciler of one journal, per cell
//! (a data journal) or in region scope (the anchor journal).

use std::{
    io, net::SocketAddr, num::NonZeroUsize, path::Path, path::PathBuf, sync::Arc, time::Duration,
};

use journal_history::JournalId;
use tokio_util::sync::CancellationToken;

use crate::stream::{
    archive::{Archive, environment_store},
    keeper::metrics,
    transport::{self, DnsDiscovery, NodeIdentity},
    writer::{Keepers, Network},
};

use super::{
    budget::{Budget, Buckets},
    custody::{Custody, Pace},
    fleet::{CommandFleet, Fleet},
    keepers::Health,
    plan::{Class, DeployPolicy, DrillPolicy, Policy},
    reconciler::{Reconciler, Settings},
    steward::Steward,
};

pub const USAGE: &str = "Usage: logkeeper reconcile --config FILE";

/// The reconciler's configuration (JSON).
///
/// The certificate must carry the `steward` role in the journal's cell, the
/// keeper pool as its pool, and the journal (`urn:logkeeper:role:steward`,
/// `urn:logkeeper:cell:<cell>`, `urn:logkeeper:pool:<keeper pool>`,
/// `urn:logkeeper:journal:<032x>`). Keepers admit it for `Custody` claims on
/// the cell's segments (scope-preserving extends only), for `Writer` claims
/// on the journal's own log (roster records and snapshots), and for
/// `RaiseCreateFloor` and `Forget`.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The journal, as 32 lowercase hex digits.
    pub journal: String,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    /// The DNS domain under which `<keeper uuid>.<domain>` resolves.
    pub discovery: String,
    /// The fleet program (`deploy/reconcile/fleet.sh`).
    pub fleet: PathBuf,
    /// Voters per segment: 3 for a data journal, 5 for the region anchor.
    pub voters: u8,
    #[serde(default = "default_tick")]
    pub tick_secs: u64,
    #[serde(default = "default_silent_after")]
    pub silent_after_secs: u64,

    // roster
    pub segments_high: u64,
    pub segments_low: u64,
    pub segments_target: u64,
    pub min_per_zone: u32,
    pub max_per_zone: u32,
    /// Roster records between snapshots of the journal's roster.
    #[serde(default = "default_snapshot_every")]
    pub snapshot_every: u64,

    // custody
    #[serde(default = "default_concurrency")]
    pub custody_concurrency: NonZeroUsize,
    #[serde(default = "default_resweep")]
    pub resweep_secs: u64,

    // deploy
    /// A restarted keeper counts as caught up after answering this long.
    #[serde(default = "default_settle")]
    pub deploy_settle_secs: u64,

    // drill
    #[serde(default = "default_drill_period")]
    pub drill_period_secs: u64,
    #[serde(default = "default_drill_per_round")]
    pub drill_per_round: usize,

    /// One token bucket per class.
    #[serde(default)]
    pub budgets: Budgets,

    #[serde(default)]
    pub metrics_listen: Option<SocketAddr>,
}

/// One budget per class (OD-SP10).
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budgets {
    #[serde(default = "default_roster_budget")]
    pub roster: Budget,
    #[serde(default = "default_custody_budget")]
    pub custody: Budget,
    #[serde(default = "default_deploy_budget")]
    pub deploy: Budget,
    #[serde(default = "default_drill_budget")]
    pub drill: Budget,
}

impl Default for Budgets {
    fn default() -> Self {
        Self {
            roster: default_roster_budget(),
            custody: default_custody_budget(),
            deploy: default_deploy_budget(),
            drill: default_drill_budget(),
        }
    }
}

impl Budgets {
    fn of(&self, class: Class) -> Budget {
        match class {
            Class::Roster => self.roster,
            Class::Custody => self.custody,
            Class::Deploy => self.deploy,
            Class::Drill => self.drill,
        }
    }
}

fn default_tick() -> u64 {
    15
}

fn default_silent_after() -> u64 {
    60
}

fn default_snapshot_every() -> u64 {
    1024
}

fn default_concurrency() -> NonZeroUsize {
    NonZeroUsize::new(64).unwrap()
}

fn default_resweep() -> u64 {
    30
}

fn default_settle() -> u64 {
    120
}

fn default_drill_period() -> u64 {
    3600
}

fn default_drill_per_round() -> usize {
    4
}

fn default_roster_budget() -> Budget {
    Budget {
        per_sec: 20.0,
        burst: 100,
    }
}

/// The stated custody rate behind live segments (SPEC §5.11 step 3).
fn default_custody_budget() -> Budget {
    Budget {
        per_sec: 200.0,
        burst: 200,
    }
}

/// At most one pin a minute: the plan already keeps one keeper in flight.
fn default_deploy_budget() -> Budget {
    Budget {
        per_sec: 1.0 / 60.0,
        burst: 1,
    }
}

fn default_drill_budget() -> Budget {
    Budget {
        per_sec: 0.1,
        burst: 8,
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_owned())
}

impl Config {
    pub fn read(path: &Path) -> io::Result<Self> {
        let config: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        config.journal()?;
        if !config.policy().valid()
            || config.tick_secs == 0
            || config.drill_period_secs == 0
            || !Class::ALL.iter().all(|class| config.budgets.of(*class).valid())
        {
            return Err(invalid(
                "reconcile policy: voters must be odd and at least 3, min_per_zone above the zone \
                 cap and at most max_per_zone, segments_target <= segments_low < segments_high, \
                 every timing and snapshot_every nonzero, and every budget positive with a burst \
                 of at least 1",
            ));
        }
        Ok(config)
    }

    pub fn journal(&self) -> io::Result<JournalId> {
        if self.journal.len() != 32 {
            return Err(invalid("journal must be 32 hex digits"));
        }
        u128::from_str_radix(&self.journal, 16)
            .map(JournalId)
            .map_err(|_| invalid("journal must be 32 hex digits"))
    }

    pub(crate) fn policy(&self) -> Policy {
        Policy {
            n: self.voters,
            silent_after_ms: self.silent_after_secs.saturating_mul(1000),
            segments_high: self.segments_high,
            segments_low: self.segments_low,
            segments_target: self.segments_target,
            min_per_zone: self.min_per_zone,
            max_per_zone: self.max_per_zone,
            snapshot_every: self.snapshot_every,
        }
    }

    fn settings(&self) -> Settings {
        Settings {
            roster: self.policy(),
            deploy: DeployPolicy {
                settle_ms: self.deploy_settle_secs.saturating_mul(1000),
            },
            drill: DrillPolicy {
                per_round: self.drill_per_round,
            },
            drill_period: Duration::from_secs(self.drill_period_secs),
        }
    }

    fn pace(&self) -> Pace {
        Pace {
            concurrency: self.custody_concurrency,
            resweep_after: Duration::from_secs(self.resweep_secs),
        }
    }
}

/// Run the reconciler until `stop`.
pub async fn run_reconciler(config: &Config, stop: CancellationToken) -> io::Result<()> {
    let journal = config.journal()?;
    let discovery = Arc::new(DnsDiscovery::new(config.discovery.clone()));
    let transport = transport::connect(
        NodeIdentity::load(&config.certificate, &config.private_key)?,
        discovery,
    );
    let keepers = Arc::new(Keepers::open(journal, Network::over(transport.clone()).await?));
    let archive = environment_store().await?.map(Archive::reader);
    let fleet: Arc<dyn Fleet> = Arc::new(CommandFleet::new(config.fleet.clone()));
    let health = Arc::new(Health::default());
    let steward = Arc::new(Steward::new(
        transport,
        keepers,
        fleet.clone(),
        archive,
        health,
        Duration::from_secs(config.silent_after_secs),
    ));
    let buckets = Buckets::new(
        config.budgets.roster,
        config.budgets.custody,
        config.budgets.deploy,
        config.budgets.drill,
    );
    let custody = Custody::new(
        steward.clone(),
        buckets.of(Class::Custody).clone(),
        config.pace(),
        stop.child_token(),
    );
    let reconciler = Arc::new(Reconciler::new(
        steward,
        custody,
        fleet.clone(),
        buckets,
        config.settings(),
    ));

    let exporter = match config.metrics_listen {
        Some(address) => {
            let listener = tokio::net::TcpListener::bind(address).await?;
            let reconciler = reconciler.clone();
            Some(tokio::spawn(metrics::serve(listener, stop.clone(), move || {
                let text = reconciler.render();
                async move { text }
            })))
        }
        None => None,
    };

    let tick = Duration::from_secs(config.tick_secs);
    loop {
        if let Err(error) = reconciler.tick().await {
            eprintln!("reconcile tick failed: {error}");
        }
        // Wake on the next lifecycle notice or after one tick.
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = fleet_wait(&*fleet, tick) => {}
        }
    }
    if let Some(exporter) = exporter {
        let _ = exporter.await;
    }
    Ok(())
}

async fn fleet_wait(fleet: &dyn Fleet, tick: Duration) {
    if fleet.wait(tick).await.is_err() {
        // A failing notice source must not spin the loop.
        tokio::time::sleep(tick).await;
    }
}

/// `logkeeper reconcile --config FILE`.
pub async fn command(args: &[String], stop: CancellationToken) -> io::Result<()> {
    let [flag, file] = args else {
        return Err(invalid(USAGE));
    };
    if flag != "--config" {
        return Err(invalid(USAGE));
    }
    let config = Config::read(Path::new(file))?;
    run_reconciler(&config, stop).await
}
