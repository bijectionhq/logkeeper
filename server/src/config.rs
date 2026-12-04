//! Configuration read by the keeper process.

use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use logkeeper_keeper::SyncMode;

fn display_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn default_identity_reload_ms() -> u64 {
    1000
}

/// A keeper process's configuration (SPEC r4 §2): the keeper serves the
/// segment wire from a durable [`logkeeper_keeper::SegmentStore`] under `<data>/segments`.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Must match the certificate's `urn:logkeeper:node` UUID.
    pub keeper: uuid::Uuid,
    pub listen: SocketAddr,
    /// Prometheus text at `/metrics` over plain HTTP, normally loopback.
    #[serde(default)]
    pub metrics_listen: Option<SocketAddr>,
    /// The data mount: the segment WAL.
    pub data: PathBuf,
    /// This keeper's zone. Geneses must name it under this zone (Q6(d)).
    pub zone: String,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub ca: PathBuf,
    #[serde(default)]
    pub sync_mode: SyncMode,
    /// `q`: writer silence before a non-writer fence is admitted. A cell
    /// constant; writers use the same value (`NodeConfig::quiet_ms`).
    pub quiet_ms: u64,
    /// Most live segments held (`Full` beyond).
    #[serde(default = "default_capacity")]
    pub capacity: usize,
    /// Keeper expiry: an empty segment with no append for this long is dropped
    /// to a tombstone. Hours; at least 60 × `q`.
    #[serde(default = "default_expiry_secs")]
    pub segment_expiry_secs: u64,
    /// Advertise this keeper under `hint/<cell>/<zone>/<bucket>/` (liveness
    /// hints only, SCALE-v1 S1).
    #[serde(default)]
    pub hints: Option<HintConfig>,
    /// How often to check `certificate`, `private_key`, and `ca` for hot reload
    /// (default 1000 ms, `IDEAL.md` §0.3 item 2).
    #[serde(default = "default_identity_reload_ms")]
    pub identity_reload_ms: u64,
}

/// Where and how a keeper advertises itself.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HintConfig {
    /// The cell this keeper serves.
    pub cell: String,
    /// The cell's bucket, `s3://<bucket>`.
    pub bucket: Option<String>,
    /// A loopback keeper may publish to the cell's local register directory.
    pub directory: Option<PathBuf>,
    /// The hosted `host:port`. A file hint uses the actual loopback listener.
    pub advertise: Option<String>,
    /// How long a hint stays live; it is republished every third of it.
    #[serde(default = "default_hint_ttl_secs")]
    pub ttl_secs: u64,
    /// `B`, the cell's hint buckets per zone: a cell constant fixed at cell
    /// creation (default `logkeeper_proto::HINT_BUCKETS`). Every keeper and
    /// node of the cell must use the same value.
    #[serde(default = "default_hint_buckets")]
    pub buckets: u32,
}

fn default_hint_buckets() -> u32 {
    logkeeper_proto::HINT_BUCKETS
}

fn default_hint_ttl_secs() -> u64 {
    30
}

fn default_expiry_secs() -> u64 {
    logkeeper_keeper::DEFAULT_EXPIRY_MS / 1000
}

fn default_capacity() -> usize {
    1 << 20
}

impl Config {
    pub fn read(path: &Path) -> io::Result<Self> {
        serde_json::from_slice(&std::fs::read(path)?).map_err(display_error)
    }
}
