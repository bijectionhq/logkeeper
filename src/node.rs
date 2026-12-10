//! A node's configuration of the log (`IDEAL.md` §0): its scope, the head
//! registers' object store, its per-segment key home (`keyhome::SegmentKeys`),
//! writer silence `q`, beacon interval, delay bound `d_max`, segment lifetime
//! `D_seg`, and keeper discovery. Keepers never access the key home; only
//! nodes do.

use logkeeper_contract::Zone;
use std::collections::HashMap;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use logkeeper_contract::BoxFuture;
use logkeeper_contract::{CellId, KeeperId, Member, NodeId, PoolId};
use logkeeper_contract::{IdentityVerifier, RootFetch, SegmentKeys};
use parking_lot::Mutex;

use crate::hints::{BucketDepths, HintStore, MemberLookup, NODE_BUCKETS, keeper_set_ranked};
use logkeeper_proto::KeeperHint;
use crate::net::{S3Registers, TransportPort};
use crate::register::RegisterStore;
use crate::log::{KeeperSet, Log, LogConfig};
use logkeeper_net::{NodeIdentity, ReloadingIdentity, SharedHttpClient, StaticDiscovery, Transport, connect};

/// One keeper a node may place segments on, from its configuration.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfiguredKeeper {
    pub keeper: uuid::Uuid,
    pub zone: Zone,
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

    /// Opens the key home. `http` is the embedding process's transport for
    /// the KMS clients; Logkeeper links no AWS HTTP client of its own.
    #[cfg(feature = "key-home")]
    pub async fn open(&self, http: SharedHttpClient) -> io::Result<Arc<dyn SegmentKeys>> {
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
            let http = http.clone();
            async move {
                let aws = aws_config::defaults(aws_config::BehaviorVersion::latest())
                    .region(region)
                    .http_client(http)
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
    pub async fn open(&self, _http: SharedHttpClient) -> io::Result<Arc<dyn SegmentKeys>> {
        self.regions()?;
        Err(invalid(
            "segment_keys requires a build with the key-home feature",
        ))
    }
}

/// How this node obtains its placement candidates and keeper addresses.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum Discovery {
    /// Use the configured keepers.
    #[default]
    Static,
    /// Walk the configured zones' hint tries, with this many hash points per zone.
    Hints {
        zones: Vec<Zone>,
        #[serde(default = "default_buckets")]
        buckets: NonZeroUsize,
    },
}

fn default_buckets() -> NonZeroUsize {
    NonZeroUsize::new(NODE_BUCKETS).expect("positive default bucket count")
}

/// A connected node, with a refreshable directory in hint mode.
#[allow(clippy::large_enum_variant)]
pub enum ConnectedLog {
    Static(Log),
    Hints { log: Log, directory: KeeperDirectory },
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
    pub discovery: Discovery,
    /// How long `Log::bounded_time` reuses a witnessed interval, in ms
    /// (default `WITNESS_REUSE` = 1000; 0: never, SCALE-v1 S3).
    #[serde(default)]
    pub witness_reuse_ms: Option<u64>,
    /// Most appends one writer keeps claimed and undelivered (default 16,
    /// 1 to 1024; API-v1 §5.4, EG5.1).
    #[serde(default)]
    pub pipeline_depth: Option<usize>,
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
        if let Some(ms) = self.witness_reuse_ms {
            config.witness_reuse = Duration::from_millis(ms);
        }
        if let Some(depth) = self.pipeline_depth {
            config.pipeline_depth = depth;
        }
        config.validate().map_err(invalid)?;
        Ok(config)
    }

    pub fn bucket(&self) -> io::Result<&str> {
        self.registers
            .strip_prefix("s3://")
            .map(|rest| rest.trim_end_matches('/'))
            .filter(|bucket| !bucket.is_empty() && !bucket.contains('/'))
            .ok_or_else(|| invalid("registers must be s3://<bucket>"))
    }

    fn scope_for(&self, identity: &NodeIdentity) -> io::Result<(CellId, PoolId)> {
        let cell = CellId::new(self.cell.clone()).ok_or_else(|| invalid("cell name"))?;
        let pool = PoolId::new(self.pool.clone()).ok_or_else(|| invalid("pool name"))?;
        let scope = &identity.caller().scope;
        if scope.cell != cell || scope.pool != pool {
            return Err(invalid("the certificate names another cell or pool"));
        }
        Ok((cell, pool))
    }

    fn keeper_set(&self) -> KeeperSet {
        KeeperSet::new(self.keepers.iter().map(|keeper| Member {
            keeper: KeeperId(keeper.keeper.as_u128()),
            zone: keeper.zone.clone(),
        }).collect())
    }

    fn seed(&self) -> impl Iterator<Item = (KeeperId, String)> + '_ {
        self.keepers.iter().map(|keeper| (KeeperId(keeper.keeper.as_u128()), keeper.address.clone()))
    }

    /// Builds a log over caller-supplied storage and keeper address resolution.
    pub fn connect_with(
        &self,
        identity: NodeIdentity,
        registers: Arc<dyn RegisterStore>,
        segment_keys: Arc<dyn SegmentKeys>,
        addresses: Arc<dyn logkeeper_net::Discovery>,
        roots: Arc<dyn RootFetch>,
    ) -> io::Result<Log> {
        let scope = self.scope_for(&identity)?;
        let verifier = Arc::new(identity.identity_verifier());
        self.log_over(connect(identity, addresses), registers, segment_keys, roots, scope, verifier)
    }

    fn log_over(
        &self,
        transport: Arc<dyn Transport>,
        registers: Arc<dyn RegisterStore>,
        segment_keys: Arc<dyn SegmentKeys>,
        roots: Arc<dyn RootFetch>,
        (cell, pool): (CellId, PoolId),
        verifier: Arc<dyn IdentityVerifier>,
    ) -> io::Result<Log> {
        Log::new(
            Arc::new(TransportPort::new(transport)), registers, segment_keys,
            self.keeper_set(), cell, pool, self.log_config()?, verifier, roots,
        )
        .map_err(invalid)
    }

    /// Opens the configured storage and keeper discovery and loads the node's
    /// TLS identity. A hint-configured node refreshes before returning.
    /// `http` is the embedding process's transport for every AWS client.
    pub async fn connect(&self, roots: Arc<dyn RootFetch>, http: SharedHttpClient) -> io::Result<ConnectedLog> {
        let reloading = Arc::new(ReloadingIdentity::load(
            self.certificate.clone(), self.private_key.clone(), self.ca.clone(),
        )?);
        let identity = reloading.current();
        let scope = self.scope_for(&identity)?;
        let keys_cfg = self.segment_keys.as_ref().ok_or_else(|| invalid("node config requires segment_keys"))?;
        let segment_keys = keys_cfg.open(http.clone()).await?;
        let registers = Arc::new(S3Registers::from_env(self.bucket()?.to_owned(), http).await);
        let directory = match &self.discovery {
            Discovery::Static => None,
            Discovery::Hints { zones, buckets } => Some(KeeperDirectory::new(
                registers.clone(), scope.0.clone(), zones.clone(), *buckets, self.seed(),
            )?),
        };
        let addresses: Arc<dyn logkeeper_net::Discovery> = match &directory {
            Some(directory) => directory.discovery().clone(),
            None => Arc::new(StaticDiscovery::new(self.seed())),
        };
        let transport = connect(identity, addresses);
        let log = self.log_over(transport.clone(), registers, segment_keys, roots, scope, reloading.clone())?;
        let weak = Arc::downgrade(&transport);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(transport) = weak.upgrade() else { return };
                if matches!(reloading.reload(), Ok(true)) {
                    let _ = transport.renew(reloading.current());
                }
            }
        });
        match directory {
            Some(directory) => {
                directory.refresh(&log).await?;
                Ok(ConnectedLog::Hints { log, directory })
            }
            None => Ok(ConnectedLog::Static(log)),
        }
    }
}

/// A live hint wins over the immutable seed. An unknown address falls back
/// to the configured zones' member lookup and shares its expiry cache.
pub struct HintDiscovery {
    addresses: HashMap<KeeperId, String>,
    lookup: MemberLookup,
}

impl HintDiscovery {
    pub fn new(seed: impl IntoIterator<Item = (KeeperId, String)>, lookup: MemberLookup) -> Self {
        Self { addresses: seed.into_iter().collect(), lookup }
    }

    /// Learn live address candidates. The hint that expires later wins.
    pub fn learn(&self, hints: impl IntoIterator<Item = KeeperHint>) {
        self.lookup.learn(hints);
    }
}

impl logkeeper_net::Discovery for HintDiscovery {
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<String>> {
        let now = now_ms();
        let known = self.lookup.cached(keeper, now).map(|hint| hint.address)
            .or_else(|| self.addresses.get(&keeper).cloned());
        Box::pin(async move {
            if let Some(address) = known {
                return Ok(address);
            }
            match self.lookup.hint(keeper, now).await {
                Ok(Some(hint)) => Ok(hint.address),
                Ok(None) => Err(io::Error::new(io::ErrorKind::NotFound, "no hint names this keeper")),
                Err(error) => Err(io::Error::other(format!("keeper hint lookup: {error:?}"))),
            }
        })
    }
}

/// One keeper directory can refresh the placement sets of all the pool logs
/// in a cell. Give those logs the same address resolver from `discovery()`.
pub struct KeeperDirectory {
    discovery: Arc<HintDiscovery>,
    buckets: NonZeroUsize,
    depths: Mutex<HashMap<NodeId, BucketDepths>>,
}

impl KeeperDirectory {
    pub fn new(
        hints: Arc<dyn HintStore>,
        cell: CellId,
        zones: Vec<Zone>,
        buckets: NonZeroUsize,
        seed: impl IntoIterator<Item = (KeeperId, String)>,
    ) -> io::Result<Self> {
        if zones.is_empty() {
            return Err(invalid("hint discovery requires at least one configured zone"));
        }
        let lookup = MemberLookup::new(hints, cell, zones);
        Ok(Self {
            discovery: Arc::new(HintDiscovery::new(seed, lookup)),
            buckets,
            depths: Mutex::default(),
        })
    }

    /// The discovery this directory teaches: hand it to each log's
    /// transport.
    pub fn discovery(&self) -> &Arc<HintDiscovery> {
        &self.discovery
    }

    /// Reads the leaves of this node's hash points in the configured zones
    /// (SCALE-v1.1 S6, S8: GETs only, in steady state `buckets × zones`,
    /// walking from the depths the last refresh found), learns their live keepers' addresses, and
    /// places new segments on their eligible keepers. Returns how many are
    /// eligible.
    pub async fn refresh(&self, log: &Log) -> io::Result<usize> {
        let now = now_ms();
        let node = log.node();
        let mut depths = self.depths.lock().get(&node).cloned().unwrap_or_default();
        let read = self.discovery.lookup.refresh(node, self.buckets.get(), &mut depths, now)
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
    use logkeeper_net::Discovery as _;

    struct EmptyHints;

    impl HintStore for EmptyHints {
        fn get(&self, _key: String) -> BoxFuture<'_, Result<Option<Vec<u8>>, crate::RegisterError>> {
            Box::pin(async { Ok(None) })
        }
    }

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
        assert_eq!(node.keeper_set().choose(1, &Default::default()), None);
        let late = config(&format!(r#"{base},"beacon_interval_ms":600}}"#));
        assert!(late.log_config().is_err(), "2 * 600 + 100 > 1000");
        let zero_dseg = config(&format!(r#"{base},"segment_lifetime_secs":0}}"#));
        assert!(zero_dseg.log_config().is_err(), "D_seg must be positive");
        assert_eq!(timing.pipeline_depth, crate::log::DEFAULT_PIPELINE_DEPTH);
        let deep = config(&format!(r#"{base},"pipeline_depth":64}}"#));
        assert_eq!(deep.log_config().unwrap().pipeline_depth, 64);
        for depth in [0, crate::log::MAX_PIPELINE_DEPTH + 1] {
            let bad = config(&format!(r#"{base},"pipeline_depth":{depth}}}"#));
            assert!(bad.log_config().is_err(), "EG5.1: the pipeline depth is bounded");
        }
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

    #[test]
    fn discovery_modes_parse_with_their_own_fields() {
        let fields = r#"{"cell":"c","pool":"p","registers":"s3://heads","quiet_ms":1000,
            "certificate":"c.pem","private_key":"k.pem","ca":"ca.pem""#;
        let parse = |extra| serde_json::from_str::<NodeConfig>(&format!("{fields}{extra}}}"));
        assert_eq!(parse("").unwrap().discovery, Discovery::Static);
        let hints = parse(r#","discovery":{"mode":"hints","zones":["a"]}"#).unwrap();
        assert_eq!(
            hints.discovery,
            Discovery::Hints { zones: vec![Zone::new("a").unwrap()], buckets: default_buckets() },
        );
        assert!(parse(r#","discovery":{"mode":"hints","zones":["a"],"buckets":0}"#).is_err());
        assert!(parse(r#","discovery":{"mode":"hints","zones":[""]}"#).is_err());
        assert!(parse(r#","keeper_hints":true"#).is_err());
        assert!(KeeperDirectory::new(
            Arc::new(EmptyHints), CellId::new("c").unwrap(), Vec::new(), default_buckets(), [],
        ).is_err());
    }

    /// `HintDiscovery::learn`: an address learned from a hint resolves
    /// through `Discovery::locate` while the hint is live, wins over the
    /// seed's, keeps the later-expiring hint, and stops resolving once its
    /// hint has expired.
    #[tokio::test]
    async fn learned_addresses_resolve_through_locate() {
        use logkeeper_proto::HintState;

        let hint = |keeper: u128, address: &str, expires_at_ms: u64| {
            KeeperHint::of(KeeperId(keeper), Zone::new("a").unwrap(), address, HintState::Active, expires_at_ms, 10)
        };
        let far = u64::MAX / 2;
        let seeded = || HintDiscovery::new(
            [(KeeperId(1), "seed:1".to_owned())],
            MemberLookup::new(Arc::new(EmptyHints), CellId::new("c").unwrap(), vec![Zone::new("a").unwrap()]),
        );
        let discovery = seeded();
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
        let fresh = seeded();
        fresh.learn([hint(1, "gone:1", 1), hint(3, "gone:3", 1)]);
        assert_eq!(fresh.locate(KeeperId(1)).await.unwrap(), "seed:1");
        assert_eq!(fresh.locate(KeeperId(3)).await.unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
