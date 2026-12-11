//! Configuration read by the keeper process.

use logkeeper_contract::{PoolId, Zone};
use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
};

fn display_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn default_identity_reload_ms() -> u64 {
    1000
}

/// A keeper process's configuration (SPEC §2): the keeper serves the
/// segment wire from a durable [`logkeeper_keeper::SegmentStore`] under `<data>/segments`.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Must match the certificate's `urn:logkeeper:node` UUID.
    pub keeper: uuid::Uuid,
    pub listen: SocketAddr,
    /// Total space for admitted request and reply bodies in MiB.
    #[serde(default = "default_in_flight_memory_mib")]
    pub in_flight_memory_mib: u64,
    /// Prometheus text at `/metrics` over plain HTTP. Omit to disable.
    /// A non-loopback address requires `metrics_bearer_token_file`.
    #[serde(default)]
    pub metrics_listen: Option<SocketAddr>,
    /// File containing the bearer token required by GET and HEAD scrapes.
    #[serde(default)]
    pub metrics_bearer_token_file: Option<PathBuf>,
    /// The data mount: the segment WAL.
    pub data: PathBuf,
    /// This keeper's zone. Geneses must name it under this zone (Q6(d)).
    pub zone: Zone,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub ca: PathBuf,
    /// `q`: writer silence before a non-writer fence is admitted. A cell
    /// constant; writers use the same value (`LogConfig::quiet`).
    pub quiet_ms: u64,
    /// Most live segments held (`Full` beyond).
    #[serde(default = "default_capacity")]
    pub capacity: usize,
    /// SCALE-v1.1 S7: start draining. A draining keeper refuses every new
    /// segment's genesis (`SegRefusal::Draining`), advertises `Draining` in
    /// its hint so placement skips it, and keeps serving the segments it
    /// holds until they roll away. `SIGUSR1` enters draining at run time
    /// (`docs/operator-guide.md`).
    #[serde(default)]
    pub draining: bool,
    /// Keeper expiry: an empty segment with no append for this long is dropped
    /// to a tombstone. Hours; at least 60 × `q`.
    #[serde(default = "default_expiry_secs")]
    pub segment_expiry_secs: u64,
    /// Advertise this keeper in its leaf `hint/<cell>/<zone>/b<p>/` of its
    /// zone's bucket trie (liveness hints only, SCALE-v1 S1, v1.1 S6). The
    /// trie splits itself; there is no bucket count to configure.
    #[serde(default)]
    pub hints: Option<HintConfig>,
    /// A Logkeeper-owned directory for the configured pools.
    #[serde(default)]
    pub advance_directory: Option<AdvanceDirectoryConfig>,
    /// Retry interval for a pending certificate renewal (default 1000 ms).
    /// The first check is scheduled at the certificate renewal point.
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
}

/// Storage and the cell clock bound for the signed advance directory.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdvanceDirectoryConfig {
    pub bucket: Option<String>,
    pub directory: Option<PathBuf>,
    pub pools: Vec<PoolId>,
    pub drift_ms: u64,
}

fn default_in_flight_memory_mib() -> u64 {
    256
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
