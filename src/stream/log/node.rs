//! A node's configuration of the r4 log: its scope, the head registers'
//! object store, writer silence `q`, the beacon interval, the delay bound
//! `d_max`, and where it finds keepers: the hints keepers publish under
//! `keeper/<cell>/` (`keeper_hints`, SPEC r4 §5.4; refreshed through a
//! [`KeeperDirectory`]), or a configured list. [`NodeConfig::connect`]
//! builds the node's [`Log`] over mTLS.
//!
//! The configuration is JSON, for example:
//!
//! ```json
//! {
//!   "cell": "c1", "pool": "p1",
//!   "registers": "s3://heads-bucket",
//!   "quiet_ms": 1000, "beacon_interval_ms": 333, "delay_bound_ms": 100,
//!   "keepers": [{"keeper": "<uuid>", "zone": "a", "address": "10.0.0.1:5448"}],
//!   "certificate": "node.pem", "private_key": "node.key", "ca": "ca.pem"
//! }
//! ```

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use std::collections::HashMap;

use journal_contract::BoxFuture;
use journal_contract::next::log::{CellId, KeeperId, Member, PoolId};
use parking_lot::Mutex;

use super::net::TransportPort;
use super::hints::{HintStore, S3Hints, keeper_set};
use super::register::{RegisterStore, S3Registers};
use super::{KeeperSet, Log, LogConfig};
use crate::stream::transport::{Discovery, NodeIdentity, connect};

/// One keeper a node may place segments on, from its configuration (the
/// self-advertised record is `hints::KeeperHint`).
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfiguredKeeper {
    /// The keeper's certificate UUID.
    pub keeper: uuid::Uuid,
    /// The zone its certificate names.
    pub zone: String,
    /// `host:port` of its segment wire.
    pub address: String,
    /// Its fence key: the Ed25519 public key (64 hex digits) the keeper
    /// prints at start and advertises in its hint.
    pub fence_key: String,
}

/// Parses 64 hex digits into a 32-byte key.
pub fn parse_key_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// A node's log configuration.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    /// The node's `{cell, pool}`; must match its certificate.
    pub cell: String,
    pub pool: String,
    /// The head registers' object store: `s3://<bucket>`.
    pub registers: String,
    /// `q`: writer silence before a non-writer fence. A cell constant: the
    /// keepers' `quiet_ms` must be the same.
    pub quiet_ms: u64,
    /// The idle writer's beacon interval; at most `(q − d_max) / 2`.
    /// Default `q / 3`.
    #[serde(default)]
    pub beacon_interval_ms: Option<u64>,
    /// `d_max`, the network delay bound assumed for liveness. Default
    /// `q / 10`.
    #[serde(default)]
    pub delay_bound_ms: Option<u64>,
    /// Keepers to start from. With `keeper_hints`, the hints replace them
    /// at each [`KeeperDirectory::refresh`].
    #[serde(default)]
    pub keepers: Vec<ConfiguredKeeper>,
    /// Place segments on the keepers that advertise themselves under
    /// `keeper/<cell>/` in the registers bucket (SPEC r4 §5.4).
    #[serde(default)]
    pub keeper_hints: bool,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub ca: PathBuf,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

impl NodeConfig {
    pub fn read(path: &Path) -> io::Result<Self> {
        serde_json::from_slice(&std::fs::read(path)?).map_err(|e| invalid(e.to_string()))
    }

    /// The log's timing, checked against the beacon bound (Q9).
    pub fn log_config(&self) -> io::Result<LogConfig> {
        let mut config = LogConfig::new(Duration::from_millis(self.quiet_ms));
        if let Some(ms) = self.beacon_interval_ms {
            config.beacon_interval = Duration::from_millis(ms);
        }
        if let Some(ms) = self.delay_bound_ms {
            config.delay_bound = Duration::from_millis(ms);
        }
        config.validate().map_err(invalid)?;
        Ok(config)
    }

    /// The head registers' bucket.
    pub fn bucket(&self) -> io::Result<&str> {
        self.registers
            .strip_prefix("s3://")
            .map(|rest| rest.trim_end_matches('/'))
            .filter(|bucket| !bucket.is_empty() && !bucket.contains('/'))
            .ok_or_else(|| invalid("registers must be s3://<bucket>"))
    }

    fn scope(&self) -> io::Result<(CellId, PoolId)> {
        Ok((
            CellId::new(self.cell.clone()).ok_or_else(|| invalid("cell name"))?,
            PoolId::new(self.pool.clone()).ok_or_else(|| invalid("pool name"))?,
        ))
    }

    fn keeper_set(&self) -> io::Result<KeeperSet> {
        Ok(KeeperSet::new(
            self.keepers
                .iter()
                .map(|hint| {
                    Ok(Member {
                        keeper: KeeperId(hint.keeper.as_u128()),
                        zone: hint.zone.clone(),
                        key: parse_key_hex(&hint.fence_key)
                            .ok_or_else(|| invalid("a keeper's fence_key must be 64 hex digits"))?,
                    })
                })
                .collect::<io::Result<_>>()?,
        ))
    }

    /// The node's log over mTLS, with heads in `registers`.
    pub fn connect_with(
        &self,
        identity: NodeIdentity,
        registers: Arc<dyn RegisterStore>,
    ) -> io::Result<Log> {
        let (cell, pool) = self.scope()?;
        let scope = &identity.caller().scope;
        if scope.cell != cell || scope.pool != pool {
            return Err(invalid("the certificate names another cell or pool"));
        }
        let discovery = HintDiscovery::new(self.keepers.iter().map(|hint| {
            (
                journal_history::KeeperId(hint.keeper.as_u128()),
                hint.address.clone(),
            )
        }));
        self.connect_over(identity, registers, Arc::new(discovery))
    }

    fn connect_over(
        &self,
        identity: NodeIdentity,
        registers: Arc<dyn RegisterStore>,
        discovery: Arc<dyn Discovery>,
    ) -> io::Result<Log> {
        let (cell, pool) = self.scope()?;
        let config = self.log_config()?;
        let transport = connect(identity, discovery);
        Log::new(
            Arc::new(TransportPort::new(transport)),
            registers,
            self.keeper_set()?,
            cell,
            pool,
            config,
        )
        .map_err(invalid)
    }

    /// The node's log over mTLS, with heads in the configured S3 bucket
    /// (ambient AWS configuration). With `keeper_hints`, also the
    /// directory to [`KeeperDirectory::refresh`] periodically.
    pub async fn connect(&self) -> io::Result<(Log, Option<KeeperDirectory>)> {
        let identity = NodeIdentity::load_with_ca(&self.certificate, &self.private_key, &self.ca)?;
        let registers = Arc::new(S3Registers::from_env(self.bucket()?.to_owned()).await);
        if !self.keeper_hints {
            return Ok((self.connect_with(identity, registers)?, None));
        }
        let hints = Arc::new(S3Hints::from_env(self.bucket()?.to_owned()).await);
        let (log, directory) = self.connect_with_hints(identity, registers, hints)?;
        directory.refresh(&log).await?;
        Ok((log, Some(directory)))
    }

    /// The node's log over mTLS, placing segments on keepers from `hints`.
    pub fn connect_with_hints(
        &self,
        identity: NodeIdentity,
        registers: Arc<dyn RegisterStore>,
        hints: Arc<dyn HintStore>,
    ) -> io::Result<(Log, KeeperDirectory)> {
        let (cell, pool) = self.scope()?;
        let scope = &identity.caller().scope;
        if scope.cell != cell || scope.pool != pool {
            return Err(invalid("the certificate names another cell or pool"));
        }
        let discovery = Arc::new(HintDiscovery::new(self.keepers.iter().map(|hint| {
            (
                journal_history::KeeperId(hint.keeper.as_u128()),
                hint.address.clone(),
            )
        })));
        let log = self.connect_over(identity, registers, discovery.clone())?;
        Ok((
            log,
            KeeperDirectory {
                cell: self.cell.clone(),
                hints,
                discovery,
            },
        ))
    }
}

/// Keeper addresses learned from hints. Discovery is not trusted: the
/// answering certificate must name the keeper asked for.
pub struct HintDiscovery {
    addresses: Mutex<HashMap<journal_history::KeeperId, String>>,
}

impl HintDiscovery {
    pub fn new(seed: impl IntoIterator<Item = (journal_history::KeeperId, String)>) -> Self {
        Self {
            addresses: Mutex::new(seed.into_iter().collect()),
        }
    }
}

impl Discovery for HintDiscovery {
    fn locate(&self, keeper: journal_history::KeeperId) -> BoxFuture<'_, io::Result<String>> {
        let address = self.addresses.lock().get(&keeper).cloned().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no hint names this keeper")
        });
        Box::pin(async move { address })
    }
}

/// A node's view of the keeper hints of its cell.
pub struct KeeperDirectory {
    cell: String,
    hints: Arc<dyn HintStore>,
    discovery: Arc<HintDiscovery>,
}

impl KeeperDirectory {
    /// Lists the hints and places new segments on the eligible ones.
    /// Returns how many are eligible.
    pub async fn refresh(&self, log: &Log) -> io::Result<usize> {
        let hints = self
            .hints
            .list(&self.cell)
            .await
            .map_err(|error| io::Error::other(format!("keeper hints: {error:?}")))?;
        let now_ms = u64::try_from(super::store::wall_us() / 1000).unwrap_or(0);
        {
            let mut addresses = self.discovery.addresses.lock();
            for hint in hints.iter().filter(|hint| hint.live(now_ms)) {
                addresses.insert(journal_history::KeeperId(hint.keeper.0), hint.address.clone());
            }
        }
        let eligible = hints.iter().filter(|hint| hint.eligible(now_ms)).count();
        log.set_keepers(keeper_set(&hints, now_ms));
        Ok(eligible)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(json: &str) -> NodeConfig {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_node_config_parses_and_checks_the_beacon_bound() {
        let base = r#"{"cell":"c","pool":"p","registers":"s3://heads","quiet_ms":1000,
            "keepers":[{"keeper":"00000000-0000-0000-0000-000000000001","zone":"a","address":"h:1",
                "fence_key":"0101010101010101010101010101010101010101010101010101010101010101"}],
            "certificate":"c.pem","private_key":"k.pem","ca":"ca.pem""#;
        let node = config(&format!("{base}}}"));
        assert_eq!(node.bucket().unwrap(), "heads");
        let timing = node.log_config().unwrap();
        assert_eq!(timing.beacon_interval, Duration::from_millis(1000) / 3);
        assert_eq!(node.keeper_set().unwrap().choose(1, &Default::default()), None);
        assert_eq!(parse_key_hex(&"01".repeat(32)), Some([1; 32]));
        assert_eq!(parse_key_hex("01"), None);
        let mut bad = node.clone();
        bad.keepers[0].fence_key = "zz".repeat(32);
        assert!(bad.keeper_set().is_err());
        let late = config(&format!(r#"{base},"beacon_interval_ms":600}}"#));
        assert!(late.log_config().is_err(), "2 * 600 + 100 > 1000");
        let mut wrong = node.clone();
        wrong.registers = "http://heads".into();
        assert!(wrong.bucket().is_err());
    }
}
