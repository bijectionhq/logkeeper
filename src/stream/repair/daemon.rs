//! `logkeeper pool`: the pool manager and custodian of one journal.

use std::{io, net::SocketAddr, num::NonZeroUsize, path::Path, path::PathBuf, sync::Arc, time::Duration};

use journal_history::JournalId;
use tokio_util::sync::CancellationToken;

use crate::stream::{
    keeper::metrics,
    transport::{self, DnsDiscovery, NodeIdentity},
    writer::{Keepers, Network},
};

use super::{
    custodian::{Custodian, Pace},
    fleet::CommandFleet,
    keepers::Health,
    plan::Policy,
    pool::PoolManager,
};

pub const USAGE: &str = "Usage: logkeeper pool --config FILE";

/// The pool manager's configuration (JSON). The certificate must carry the
/// `pool` role and name this journal (`urn:logkeeper:role:pool`,
/// `urn:logkeeper:journal:<032x>`): it claims `Custody` on the journal's
/// segments, appends its roster records, raises keeper floors and asks
/// keepers to forget.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The journal, as 32 lowercase hex digits.
    pub journal: String,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    /// The DNS domain under which `<keeper uuid>.<domain>` resolves.
    pub discovery: String,
    /// The fleet program (`deploy/pool/fleet.sh`).
    pub fleet: PathBuf,
    /// Voters per segment: 3 for a data journal, 5 for the region anchor.
    pub voters: u8,
    #[serde(default = "default_tick")]
    pub tick_secs: u64,
    #[serde(default = "default_silent_after")]
    pub silent_after_secs: u64,
    pub segments_high: u64,
    pub segments_low: u64,
    pub segments_target: u64,
    pub min_per_zone: u32,
    pub max_per_zone: u32,
    #[serde(default = "default_concurrency")]
    pub custody_concurrency: NonZeroUsize,
    #[serde(default = "default_extends_per_sec")]
    pub extends_per_sec: u32,
    #[serde(default = "default_resweep")]
    pub resweep_secs: u64,
    #[serde(default)]
    pub metrics_listen: Option<SocketAddr>,
}

fn default_tick() -> u64 {
    15
}

fn default_silent_after() -> u64 {
    60
}

fn default_concurrency() -> NonZeroUsize {
    NonZeroUsize::new(64).unwrap()
}

fn default_extends_per_sec() -> u32 {
    200
}

fn default_resweep() -> u64 {
    30
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_owned())
}

impl Config {
    pub fn read(path: &Path) -> io::Result<Self> {
        let config: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        config.journal()?;
        if !config.policy().valid() || config.tick_secs == 0 || config.extends_per_sec == 0 {
            return Err(invalid(
                "pool policy: voters must be odd and at least 3, min_per_zone above the zone cap \
                 and at most max_per_zone, segments_target <= segments_low < segments_high, \
                 and every timing nonzero",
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
        }
    }

    fn pace(&self) -> Pace {
        Pace {
            concurrency: self.custody_concurrency,
            extends_per_sec: self.extends_per_sec,
            resweep_after: Duration::from_secs(self.resweep_secs),
            silent_after: Duration::from_secs(self.silent_after_secs),
        }
    }
}

/// Run the pool manager and its custodian until `stop`.
pub async fn run_pool_manager(config: &Config, stop: CancellationToken) -> io::Result<()> {
    let journal = config.journal()?;
    let discovery = Arc::new(DnsDiscovery::new(config.discovery.clone()));
    let transport = transport::connect(
        NodeIdentity::load(&config.certificate, &config.private_key)?,
        discovery,
    );
    let keepers = Arc::new(Keepers::open(journal, Network::over(transport.clone()).await?));
    let health = Arc::new(Health::default());
    let custodian = Custodian::new(
        transport.clone(),
        keepers.clone(),
        health.clone(),
        config.pace(),
        stop.child_token(),
    );
    let fleet = Arc::new(CommandFleet::new(config.fleet.clone()));
    let manager = Arc::new(PoolManager::new(
        transport,
        keepers,
        fleet.clone(),
        custodian,
        health,
        config.policy(),
    ));

    let exporter = match config.metrics_listen {
        Some(address) => {
            let listener = tokio::net::TcpListener::bind(address).await?;
            let manager = manager.clone();
            Some(tokio::spawn(metrics::serve(listener, stop.clone(), move || {
                let text = manager.render();
                async move { text }
            })))
        }
        None => None,
    };

    let tick = Duration::from_secs(config.tick_secs);
    loop {
        if let Err(error) = manager.tick().await {
            eprintln!("pool tick failed: {error}");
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

async fn fleet_wait(fleet: &CommandFleet, tick: Duration) {
    use super::fleet::Fleet;
    if fleet.wait(tick).await.is_err() {
        // A failing notice source must not spin the loop.
        tokio::time::sleep(tick).await;
    }
}

/// `logkeeper pool --config FILE`.
pub async fn command(args: &[String], stop: CancellationToken) -> io::Result<()> {
    let [flag, file] = args else {
        return Err(invalid(USAGE));
    };
    if flag != "--config" {
        return Err(invalid(USAGE));
    }
    let config = Config::read(Path::new(file))?;
    run_pool_manager(&config, stop).await
}
