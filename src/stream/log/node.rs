//! A node's configuration of the r4 log: its scope, the head registers'
//! object store, writer silence `q`, the beacon interval, the delay bound
//! `d_max`, and the keepers it may place segments on (phase 3 reads
//! `keeper/<cell>/<zone>/` hints instead). [`NodeConfig::connect`] builds
//! the node's [`Log`] over mTLS.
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

use journal_contract::next::log::{CellId, KeeperId, Member, PoolId};

use super::net::TransportPort;
use super::register::{RegisterStore, S3Registers};
use super::{KeeperSet, Log, LogConfig};
use crate::stream::transport::{NodeIdentity, StaticDiscovery, connect};

/// One keeper a node may place segments on.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeeperHint {
    /// The keeper's certificate UUID.
    pub keeper: uuid::Uuid,
    /// The zone its certificate names.
    pub zone: String,
    /// `host:port` of its segment wire.
    pub address: String,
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
    pub keepers: Vec<KeeperHint>,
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

    fn keeper_set(&self) -> KeeperSet {
        KeeperSet::new(
            self.keepers
                .iter()
                .map(|hint| Member {
                    keeper: KeeperId(hint.keeper.as_u128()),
                    zone: hint.zone.clone(),
                })
                .collect(),
        )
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
        let config = self.log_config()?;
        let discovery = StaticDiscovery::new(self.keepers.iter().map(|hint| {
            (
                journal_history::KeeperId(hint.keeper.as_u128()),
                hint.address.clone(),
            )
        }));
        let transport = connect(identity, Arc::new(discovery));
        Log::new(
            Arc::new(TransportPort::new(transport)),
            registers,
            self.keeper_set(),
            cell,
            pool,
            config,
        )
        .map_err(invalid)
    }

    /// The node's log over mTLS, with heads in the configured S3 bucket
    /// (ambient AWS configuration).
    pub async fn connect(&self) -> io::Result<Log> {
        let identity = NodeIdentity::load_with_ca(&self.certificate, &self.private_key, &self.ca)?;
        let registers = Arc::new(S3Registers::from_env(self.bucket()?.to_owned()).await);
        self.connect_with(identity, registers)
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
            "keepers":[{"keeper":"00000000-0000-0000-0000-000000000001","zone":"a","address":"h:1"}],
            "certificate":"c.pem","private_key":"k.pem","ca":"ca.pem""#;
        let node = config(&format!("{base}}}"));
        assert_eq!(node.bucket().unwrap(), "heads");
        let timing = node.log_config().unwrap();
        assert_eq!(timing.beacon_interval, Duration::from_millis(1000) / 3);
        assert_eq!(node.keeper_set().choose(1, &Default::default()), None);
        let late = config(&format!(r#"{base},"beacon_interval_ms":600}}"#));
        assert!(late.log_config().is_err(), "2 * 600 + 100 > 1000");
        let mut wrong = node.clone();
        wrong.registers = "http://heads".into();
        assert!(wrong.bucket().is_err());
    }
}
