//! A node's configuration of the log (`IDEAL.md` §0): its scope, the head
//! registers' object store, its per-segment key home (`keyhome::SegmentKeys`),
//! writer silence `q`, beacon interval, delay bound `d_max`, segment lifetime
//! `D_seg`, and keeper discovery. Keepers never access the key home; only
//! nodes do.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use logkeeper_contract::BoxFuture;
use logkeeper_contract::{CellId, KeeperId, Member, NodeId, PoolId};
use logkeeper_contract::{RootFetch, SegmentKeys};
use parking_lot::Mutex;

use crate::hints::{BucketDepths, HintStore, MemberLookup, S3Hints, keeper_set_ranked, node_hints};
use logkeeper_proto::KeeperHint;
use crate::net::TransportPort;
use crate::register::{RegisterStore, S3Registers};
use crate::log::{KeeperSet, Log, LogConfig};
use logkeeper_net::{Discovery, NodeIdentity, ReloadingIdentity, connect};

/// One keeper a node may place segments on, from its configuration.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfiguredKeeper {
    pub keeper: uuid::Uuid,
    pub zone: String,
    pub address: String,
}

/// The storage domain's key home (`keyhome`) for per-segment keys at
/// `keys/<domain>/db/<db>/seg/<segment>` (SCALE-v1 S4) wrapped under a cached pool KEK at
/// `keys/<domain>/kek/<pool>`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyHomeConfig {
    pub key_home_domain: String,
    pub primary_bucket_name: String,
    pub secondary_bucket_name: String,
    /// Must be `keys/<key_home_domain>/db/` (per-database `K_S`, SCALE-v1
    /// S4): checked at startup so a
    /// mismatched domain is refused.
    pub key_prefix: String,
    pub kms_key_arn: String,
    pub kms_replica_arn: String,
}

fn kms_arn<'a>(arn: &'a str, field: &str) -> io::Result<(&'a str, &'a str)> {
    match arn.splitn(6, ':').collect::<Vec<_>>().as_slice() {
        ["arn", partition, "kms", region, account, resource]
            if !partition.is_empty()
                && !region.is_empty()
                && !account.is_empty()
                && resource.len() > "key/".len()
                && resource.starts_with("key/") =>
        {
            Ok((region, resource))
        }
        _ => Err(invalid(format!(
            "segment_keys.{field} must be a KMS key ARN: arn:<partition>:kms:<region>:<account>:key/<id>"
        ))),
    }
}

impl KeyHomeConfig {
    pub fn regions(&self) -> io::Result<(&str, &str)> {
        let domain = &self.key_home_domain;
        let one_segment = !domain.is_empty()
            && domain != "."
            && domain != ".."
            && domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if !one_segment {
            return Err(invalid("segment_keys.key_home_domain must be one path segment"));
        }
        if self.key_prefix != format!("keys/{domain}/db/") {
            return Err(invalid(format!(
                "segment_keys.key_prefix {:?} is not keys/{domain}/db/",
                self.key_prefix
            )));
        }
        if self.primary_bucket_name.is_empty()
            || self.secondary_bucket_name.is_empty()
            || self.primary_bucket_name == self.secondary_bucket_name
        {
            return Err(invalid("segment_keys needs two distinct key buckets"));
        }
        let (primary, key) = kms_arn(&self.kms_key_arn, "kms_key_arn")?;
        let (secondary, replica) = kms_arn(&self.kms_replica_arn, "kms_replica_arn")?;
        if key != replica {
            return Err(invalid(
                "segment_keys.kms_replica_arn must name a replica of kms_key_arn",
            ));
        }
        Ok((primary, secondary))
    }

    #[cfg(feature = "key-home")]
    pub async fn open(&self) -> io::Result<Arc<dyn SegmentKeys>> {
        use keyhome::{AwsKms, KeyBucket, KeyHome, ObjectStoreBucket, SegmentKeys as KhSegKeys, Versioning};

        let (primary_region, secondary_region) = self.regions()?;
        let bucket = |name: &str, region: &str| -> io::Result<Arc<dyn KeyBucket>> {
            let client = object_store::aws::AmazonS3Builder::from_env()
                .with_bucket_name(name)
                .with_region(region)
                .build()
                .map_err(|error| invalid(format!("the key bucket {name} does not open: {error}")))?;
            Ok(Arc::new(ObjectStoreBucket::new(
                name,
                Arc::new(client),
                Versioning::Unknown,
            )))
        };
        let primary = bucket(&self.primary_bucket_name, primary_region)?;
        let secondary = bucket(&self.secondary_bucket_name, secondary_region)?;
        let home = KeyHome::open(&self.key_home_domain, primary, secondary)
            .await
            .map_err(|error| invalid(format!("the key home does not open: {error}")))?;
        let client = |region: &str| {
            let region = aws_config::Region::new(region.to_owned());
            async move {
                let aws = aws_config::defaults(aws_config::BehaviorVersion::latest())
                    .region(region)
                    .load()
                    .await;
                aws_sdk_kms::Client::new(&aws)
            }
        };
        let kms = AwsKms::with_replica(
            client(primary_region).await,
            self.kms_key_arn.clone(),
            client(secondary_region).await,
            self.kms_replica_arn.clone(),
            self.key_home_domain.clone(),
        );
        Ok(Arc::new(KhSegKeys::new(Arc::new(home), Arc::new(kms))))
    }

    #[cfg(not(feature = "key-home"))]
    pub async fn open(&self) -> io::Result<Arc<dyn SegmentKeys>> {
        self.regions()?;
        Err(invalid(
            "segment_keys requires a build with the key-home feature",
        ))
    }
}

/// A node's log configuration.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    pub cell: String,
    pub pool: String,
    pub registers: String,
    pub quiet_ms: u64,
    #[serde(default)]
    pub beacon_interval_ms: Option<u64>,
    #[serde(default)]
    pub delay_bound_ms: Option<u64>,
    /// `D_seg`: maximum segment lifetime in seconds (default 86400 = 24 h).
    #[serde(default)]
    pub segment_lifetime_secs: Option<u64>,
    /// Maximum records sealed under one segment key `K_S` before rolling
    /// (default `2^30`).
    #[serde(default)]
    pub max_segment_records: Option<u64>,
    /// Production per-segment key home (`keys/<domain>/db/<db>/seg/<segment>`).
    #[serde(default)]
    pub segment_keys: Option<KeyHomeConfig>,
    #[serde(default)]
    pub keepers: Vec<ConfiguredKeeper>,
    #[serde(default)]
    pub keeper_hints: bool,
    /// The cell's zones, where the node reads keeper hints (SCALE-v1.1 S8:
    /// nothing is listed, so the node is told its zones). Default: the
    /// distinct zones of `keepers`. Required with `keeper_hints`.
    #[serde(default)]
    pub zones: Vec<String>,
    /// `b`: hash points targeted per zone, one leaf read each (default
    /// `NODE_BUCKETS` = 3, SCALE-v1 S1, v1.1 S6).
    #[serde(default)]
    pub node_buckets: Option<usize>,
    /// How long `Log::bounded_time` reuses a witnessed interval, in ms
    /// (default `WITNESS_REUSE` = 1000; 0: never, SCALE-v1 S3).
    #[serde(default)]
    pub witness_reuse_ms: Option<u64>,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub ca: PathBuf,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl NodeConfig {
    pub fn read(path: &Path) -> io::Result<Self> {
        serde_json::from_slice(&std::fs::read(path)?).map_err(|e| invalid(e.to_string()))
    }

    pub fn log_config(&self) -> io::Result<LogConfig> {
        let mut config = LogConfig::new(Duration::from_millis(self.quiet_ms));
        if let Some(ms) = self.beacon_interval_ms {
            config.beacon_interval = Duration::from_millis(ms);
        }
        if let Some(ms) = self.delay_bound_ms {
            config.delay_bound = Duration::from_millis(ms);
        }
        if let Some(secs) = self.segment_lifetime_secs {
            config.segment_lifetime = Duration::from_secs(secs);
        }
        if let Some(max) = self.max_segment_records {
            config.max_segment_records = max;
        }
        if let Some(buckets) = self.node_buckets {
            config.node_buckets = buckets;
        }
        if let Some(ms) = self.witness_reuse_ms {
            config.witness_reuse = Duration::from_millis(ms);
        }
        config.validate().map_err(invalid)?;
        Ok(config)
    }

    /// The cell's zones: `zones`, or else the distinct zones of `keepers`;
    /// sorted, without duplicates.
    pub fn zones(&self) -> Vec<String> {
        let mut zones: Vec<String> = if self.zones.is_empty() {
            self.keepers.iter().map(|keeper| keeper.zone.clone()).collect()
        } else {
            self.zones.clone()
        };
        zones.sort();
        zones.dedup();
        zones
    }

    fn hint_zones(&self) -> io::Result<Vec<String>> {
        let zones = self.zones();
        if zones.is_empty() {
            return Err(invalid("keeper hints need the cell's zones (`zones`, or `keepers`)"));
        }
        Ok(zones)
    }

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
                    })
                })
                .collect::<io::Result<_>>()?,
        ))
    }

    /// The node's log over mTLS, with heads in `registers`, per-segment
    /// keys in `segment_keys` and root objects fetched through `roots`.
    pub fn connect_with(
        &self,
        identity: NodeIdentity,
        registers: Arc<dyn RegisterStore>,
        segment_keys: Arc<dyn SegmentKeys>,
        roots: Arc<dyn RootFetch>,
    ) -> io::Result<Log> {
        let (cell, pool) = self.scope()?;
        let scope = &identity.caller().scope;
        if scope.cell != cell || scope.pool != pool {
            return Err(invalid("the certificate names another cell or pool"));
        }
        let discovery = HintDiscovery::new(self.keepers.iter().map(|hint| {
            (
                KeeperId(hint.keeper.as_u128()),
                hint.address.clone(),
            )
        }));
        self.connect_over(identity, registers, segment_keys, Arc::new(discovery), roots)
    }

    fn connect_over(
        &self,
        identity: NodeIdentity,
        registers: Arc<dyn RegisterStore>,
        segment_keys: Arc<dyn SegmentKeys>,
        discovery: Arc<dyn Discovery>,
        roots: Arc<dyn RootFetch>,
    ) -> io::Result<Log> {
        let (cell, pool) = self.scope()?;
        let config = self.log_config()?;
        let verifier = Arc::new(identity.identity_verifier());
        let transport = connect(identity, discovery);
        Log::new(
            Arc::new(TransportPort::new(transport)),
            registers,
            segment_keys,
            self.keeper_set()?,
            cell,
            pool,
            config,
            verifier,
            roots,
        )
        .map_err(invalid)
    }

    /// The node's log over mTLS, with heads in S3, per-segment keys from
    /// the configured `segment_keys` key home, and automatic identity hot
    /// reload when the certificate/key/CA files change on disk (§0.3 item 2).
    /// `roots` fetches root objects for `Checkpoint::verify`, fixed for the
    /// log's life (API-v1 condition 4).
    pub async fn connect(
        &self,
        roots: Arc<dyn RootFetch>,
    ) -> io::Result<(Log, Option<KeeperDirectory>)> {
        let reloading = Arc::new(ReloadingIdentity::load(
            self.certificate.clone(),
            self.private_key.clone(),
            self.ca.clone(),
        )?);
        let identity = reloading.current();
        let (cell, pool) = self.scope()?;
        let scope = &identity.caller().scope;
        if scope.cell != cell || scope.pool != pool {
            return Err(invalid("the certificate names another cell or pool"));
        }
        let keys_cfg = self
            .segment_keys
            .as_ref()
            .ok_or_else(|| invalid("node config requires segment_keys"))?;
        let segment_keys = keys_cfg.open().await?;
        let registers = Arc::new(S3Registers::from_env(self.bucket()?.to_owned()).await);
        let hints: Option<Arc<dyn HintStore>> = if self.keeper_hints {
            Some(Arc::new(S3Hints::from_env(self.bucket()?.to_owned()).await))
        } else {
            None
        };
        let mut discovery = HintDiscovery::new(self.keepers.iter().map(|hint| {
            (
                KeeperId(hint.keeper.as_u128()),
                hint.address.clone(),
            )
        }));
        if let Some(hints) = &hints {
            let lookup = MemberLookup::new(hints.clone(), self.cell.clone());
            lookup.set_zones(self.hint_zones()?);
            discovery = discovery.with_lookup(Arc::new(lookup));
        }
        let discovery = Arc::new(discovery);
        let transport = connect(identity, discovery.clone());
        let weak_transport = Arc::downgrade(&transport);
        let watcher_id = Arc::clone(&reloading);
        tokio::spawn(async move {
            let period = Duration::from_secs(1);
            loop {
                tokio::time::sleep(period).await;
                let Some(transport) = weak_transport.upgrade() else {
                    return;
                };
                if matches!(watcher_id.reload(), Ok(true)) {
                    let _ = transport.renew(watcher_id.current());
                }
            }
        });
        let config = self.log_config()?;
        let log = Log::new(
            Arc::new(TransportPort::new(transport)),
            registers,
            segment_keys,
            self.keeper_set()?,
            cell,
            pool,
            config,
            reloading,
            roots,
        )
        .map_err(invalid)?;
        let Some(hints) = hints else {
            return Ok((log, None));
        };
        let directory = KeeperDirectory::new(hints, self.cell.clone(), self.hint_zones()?, discovery);
        directory.refresh(&log).await?;
        Ok((log, Some(directory)))
    }

    pub fn connect_with_hints(
        &self,
        identity: NodeIdentity,
        registers: Arc<dyn RegisterStore>,
        segment_keys: Arc<dyn SegmentKeys>,
        hints: Arc<dyn HintStore>,
        roots: Arc<dyn RootFetch>,
    ) -> io::Result<(Log, KeeperDirectory)> {
        let (cell, pool) = self.scope()?;
        let scope = &identity.caller().scope;
        if scope.cell != cell || scope.pool != pool {
            return Err(invalid("the certificate names another cell or pool"));
        }
        let discovery = Arc::new(
            HintDiscovery::new(self.keepers.iter().map(|hint| {
                (
                    KeeperId(hint.keeper.as_u128()),
                    hint.address.clone(),
                )
            }))
            .with_lookup(Arc::new({
                let lookup = MemberLookup::new(hints.clone(), self.cell.clone());
                lookup.set_zones(self.hint_zones()?);
                lookup
            })),
        );
        let log = self.connect_over(identity, registers, segment_keys, discovery.clone(), roots)?;
        Ok((
            log,
            KeeperDirectory::new(hints, self.cell.clone(), self.hint_zones()?, discovery),
        ))
    }
}

/// Keeper addresses: the configured ones (the seed, kept for the
/// discovery's life), those learned from hints ([`HintDiscovery::learn`]:
/// a [`KeeperDirectory`] refresh learns its leaves' live keepers, each kept
/// until its hint expires, as the member lookup caches), and, for a member
/// of a segment another node placed, a [`MemberLookup`] of its hint (S6
/// member lookup: at most `MEMBER_LOOKUP_READS` GETs per zone once, cached
/// until the hint expires). A live learned address wins over the seed's.
pub struct HintDiscovery {
    addresses: Mutex<HashMap<KeeperId, String>>,
    /// Learned hints, by keeper: the address is used while the hint is live.
    learned: Mutex<HashMap<KeeperId, KeeperHint>>,
    lookup: Option<Arc<MemberLookup>>,
}

impl HintDiscovery {
    pub fn new(seed: impl IntoIterator<Item = (KeeperId, String)>) -> Self {
        Self {
            addresses: Mutex::new(seed.into_iter().collect()),
            learned: Mutex::default(),
            lookup: None,
        }
    }

    /// Records the addresses `hints` name (for example a refresh's, or
    /// hints the caller read itself), each until its hint expires
    /// (`KeeperHint::live`), as the member lookup caches. A keeper already
    /// learned keeps the hint that expires later. Expired hints are
    /// ignored by [`Discovery::locate`], which then falls back to the seed
    /// and the member lookup.
    pub fn learn(&self, hints: impl IntoIterator<Item = KeeperHint>) {
        let mut learned = self.learned.lock();
        for hint in hints {
            let older = matches!(
                learned.get(&hint.keeper),
                Some(known) if known.expires_at_ms > hint.expires_at_ms
            );
            if !older {
                learned.insert(hint.keeper, hint);
            }
        }
    }

    /// Resolves keepers this discovery does not know through `lookup`.
    pub fn with_lookup(mut self, lookup: Arc<MemberLookup>) -> Self {
        self.lookup = Some(lookup);
        self
    }

    /// The zones a member lookup searches.
    pub fn set_zones(&self, zones: Vec<String>) {
        if let Some(lookup) = &self.lookup {
            lookup.set_zones(zones);
        }
    }
}

impl Discovery for HintDiscovery {
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<String>> {
        let now = now_ms();
        let learned = self
            .learned
            .lock()
            .get(&keeper)
            .filter(|hint| hint.live(now))
            .map(|hint| hint.address.clone());
        let known = learned.or_else(|| self.addresses.lock().get(&keeper).cloned());
        Box::pin(async move {
            if let Some(address) = known {
                return Ok(address);
            }
            let not_found = || io::Error::new(io::ErrorKind::NotFound, "no hint names this keeper");
            let Some(lookup) = &self.lookup else {
                return Err(not_found());
            };
            match lookup.hint(keeper, now).await {
                Ok(Some(hint)) => Ok(hint.address),
                Ok(None) => Err(not_found()),
                Err(error) => Err(io::Error::other(format!("keeper hint lookup: {error:?}"))),
            }
        })
    }
}

/// A cell's keeper directory: refreshes a log's placement set from the
/// hints of its node's leaves and teaches the shared [`HintDiscovery`] their
/// addresses.
///
/// One directory per cell, shared by every log of that cell (RTDB: one log
/// per pool). Build the discovery once ([`HintDiscovery::new`] with the
/// configured keepers, [`HintDiscovery::with_lookup`] with a
/// [`MemberLookup`] over the same `HintStore` and cell, and the cell's
/// zones), give it to each pool log's transport
/// (`logkeeper_net::connect(identity, discovery.clone())`), build the
/// directory with [`KeeperDirectory::new`] over the same discovery, and
/// call [`KeeperDirectory::refresh`] for each log on a timer: every refresh
/// [`HintDiscovery::learn`]s its leaves' addresses, so every log sharing
/// the discovery reaches every keeper any of them learned. No separate
/// per-pool discovery is needed. `NodeConfig::connect` and
/// `NodeConfig::connect_with_hints` build the same thing for one log.
pub struct KeeperDirectory {
    cell: String,
    hints: Arc<dyn HintStore>,
    discovery: Arc<HintDiscovery>,
    /// Where each node's hash points last found their leaves (S6), by node:
    /// logs sharing this directory may run as different nodes.
    depths: Mutex<HashMap<NodeId, BucketDepths>>,
    /// The cell's zones (S8: from configuration, never listed).
    zones: Vec<String>,
}

impl KeeperDirectory {
    /// A directory for `cell`, reading hints from `hints` in `zones` (the
    /// cell's zones, from configuration: nothing is listed, S8) and
    /// teaching `discovery` what each refresh reads. `discovery` is the one
    /// the logs' transports locate keepers through; give it a
    /// [`MemberLookup`] over `hints` and `cell` (and the same zones) so
    /// those logs also reach members of segments other nodes placed.
    pub fn new(
        hints: Arc<dyn HintStore>,
        cell: impl Into<String>,
        zones: Vec<String>,
        discovery: Arc<HintDiscovery>,
    ) -> Self {
        Self {
            cell: cell.into(),
            hints,
            discovery,
            depths: Mutex::default(),
            zones,
        }
    }

    /// The discovery this directory teaches: hand it to each log's
    /// transport.
    pub fn discovery(&self) -> &Arc<HintDiscovery> {
        &self.discovery
    }

    /// Reads the leaves of this node's hash points in the configured zones
    /// (SCALE-v1.1 S6, S8: GETs only, in steady state `node_buckets × zones`,
    /// walking from the depths the last refresh found), learns their live keepers' addresses, and
    /// places new segments on their eligible keepers. Returns how many are
    /// eligible.
    pub async fn refresh(&self, log: &Log) -> io::Result<usize> {
        let now = now_ms();
        let node = log.node();
        let mut depths = self.depths.lock().get(&node).cloned().unwrap_or_default();
        let read = node_hints(
            self.hints.as_ref(),
            &self.cell,
            &self.zones,
            node,
            log.config().node_buckets,
            &mut depths,
            now,
        )
        .await
        .map_err(|error| io::Error::other(format!("keeper hints: {error:?}")))?;
        self.depths.lock().insert(node, depths);

        self.discovery.learn(
            read.iter()
                .filter(|ranked| ranked.hint.live(now))
                .map(|ranked| ranked.hint.clone()),
        );
        let eligible = read.iter().filter(|ranked| ranked.hint.eligible(now)).count();
        log.set_keepers(keeper_set_ranked(&read, now));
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
    fn a_node_config_parses_and_checks_bounds() {
        let base = r#"{"cell":"c","pool":"p","registers":"s3://heads","quiet_ms":1000,
            "keepers":[{"keeper":"00000000-0000-0000-0000-000000000001","zone":"a","address":"h:1"}],
            "certificate":"c.pem","private_key":"k.pem","ca":"ca.pem""#;
        let node = config(&format!("{base}}}"));
        assert_eq!(node.bucket().unwrap(), "heads");
        let timing = node.log_config().unwrap();
        assert_eq!(timing.beacon_interval, Duration::from_millis(1000) / 3);
        assert_eq!(timing.segment_lifetime, crate::log::DEFAULT_SEGMENT_LIFETIME);
        assert_eq!(node.keeper_set().unwrap().choose(1, &Default::default()), None);
        let late = config(&format!(r#"{base},"beacon_interval_ms":600}}"#));
        assert!(late.log_config().is_err(), "2 * 600 + 100 > 1000");
        let zero_dseg = config(&format!(r#"{base},"segment_lifetime_secs":0}}"#));
        assert!(zero_dseg.log_config().is_err(), "D_seg must be positive");
        let mut wrong = node.clone();
        wrong.registers = "http://heads".into();
        assert!(wrong.bucket().is_err());

        let kh = KeyHomeConfig {
            key_home_domain: "dom".into(),
            primary_bucket_name: "b1".into(),
            secondary_bucket_name: "b2".into(),
            key_prefix: "keys/dom/db/".into(),
            kms_key_arn: "arn:aws:kms:eu-west-1:111122223333:key/mrk-1".into(),
            kms_replica_arn: "arn:aws:kms:eu-central-1:111122223333:key/mrk-1".into(),
        };
        assert_eq!(kh.regions().unwrap(), ("eu-west-1", "eu-central-1"));
        let mut bad_prefix = kh.clone();
        bad_prefix.key_prefix = "keys/dom/logkeeper/".into();
        assert!(bad_prefix.regions().is_err());
        // The pre-S4 flat layout is refused too.
        let mut flat = kh.clone();
        flat.key_prefix = "keys/dom/seg/".into();
        assert!(flat.regions().is_err());
    }

    /// `HintDiscovery::learn`: an address learned from a hint resolves
    /// through `Discovery::locate` while the hint is live, wins over the
    /// seed's, keeps the later-expiring hint, and stops resolving once its
    /// hint has expired.
    #[tokio::test]
    async fn learned_addresses_resolve_through_locate() {
        use logkeeper_proto::HintState;

        let hint = |keeper: u128, address: &str, expires_at_ms: u64| {
            KeeperHint::of(KeeperId(keeper), "a", address, HintState::Active, expires_at_ms, 10)
        };
        let far = u64::MAX / 2;
        let discovery = HintDiscovery::new([(KeeperId(1), "seed:1".to_owned())]);
        assert_eq!(discovery.locate(KeeperId(1)).await.unwrap(), "seed:1");
        let unknown = discovery.locate(KeeperId(2)).await.unwrap_err();
        assert_eq!(unknown.kind(), io::ErrorKind::NotFound);

        discovery.learn([hint(1, "learned:1", far), hint(2, "learned:2", far)]);
        assert_eq!(discovery.locate(KeeperId(1)).await.unwrap(), "learned:1");
        assert_eq!(discovery.locate(KeeperId(2)).await.unwrap(), "learned:2");

        // An older hint (expiring earlier) does not replace a newer one.
        discovery.learn([hint(2, "old:2", far - 1)]);
        assert_eq!(discovery.locate(KeeperId(2)).await.unwrap(), "learned:2");

        // An expired hint resolves nothing: keeper 3 is unknown, keeper 1
        // falls back to its seed.
        let fresh = HintDiscovery::new([(KeeperId(1), "seed:1".to_owned())]);
        fresh.learn([hint(1, "gone:1", 1), hint(3, "gone:3", 1)]);
        assert_eq!(fresh.locate(KeeperId(1)).await.unwrap(), "seed:1");
        assert_eq!(fresh.locate(KeeperId(3)).await.unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
