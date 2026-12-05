//! The keeper process's serving loop (SPEC r4 §2): its [`Config`], the
//! segment store it opens, the identity reload, hint and metrics tasks, and
//! the accept loop that hands each connection to
//! `logkeeper_net::serve_connection` with the store as its
//! [`SegmentService`] ([`KeeperService`]).
//!
//! TLS, certificates and connections are `logkeeper-net`'s; the state
//! machine and its store are `logkeeper-keeper`'s.

use std::{io, sync::Arc, time::Duration};

use logkeeper_contract::{CellId, IdentitySigner, IdentityVerifier, KeeperId};
use logkeeper_keeper::{KeeperIdentity, SegmentStore, StoreSettings};
use logkeeper_net::{NodeIdentity, ReloadingIdentity, SegmentService, serve_connection};
use tokio::{net::TcpListener, task::JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{config::Config, hints, metrics, service::KeeperService};

const MIB: u64 = 1 << 20;
// Allow for TLS, the connection task and the normal in-flight request/reply
// buffers. Large requests and the segment store also use process memory.
const CONNECTION_RESERVATION: u64 = 16 * MIB;
const DEFAULT_CONNECTION_MEMORY: u64 = 256 * MIB;

fn connection_limit() -> io::Result<usize> {
    let budget = match std::env::var("LOGKEEPER_CONNECTION_MEMORY_MIB") {
        Ok(value) => value.parse::<u64>().ok().and_then(|mib| mib.checked_mul(MIB))
            .filter(|bytes| *bytes >= CONNECTION_RESERVATION)
            .ok_or_else(|| invalid("LOGKEEPER_CONNECTION_MEMORY_MIB must be at least 16 MiB"))?,
        Err(std::env::VarError::NotPresent) => memory_limit()
            .map_or(DEFAULT_CONNECTION_MEMORY, |bytes| bytes / 4),
        Err(error) => return Err(invalid(error.to_string())),
    };
    Ok(connections_for(budget))
}

fn connections_for(budget: u64) -> usize {
    usize::try_from((budget / CONNECTION_RESERVATION).max(1)).unwrap_or(usize::MAX)
}

fn memory_limit() -> Option<u64> {
    let host = std::fs::read_to_string("/proc/meminfo").ok().and_then(|info| {
        let total = info.lines().find_map(|line| line.strip_prefix("MemTotal:"))?;
        total.split_whitespace().next()?.parse::<u64>().ok()?.checked_mul(1024)
    });
    [
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ]
    .into_iter()
    .filter_map(|path| std::fs::read_to_string(path).ok()?.trim().parse::<u64>().ok())
    .chain(host)
    .min()
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

impl Config {
    /// Open the segment store (ciphertext only, zero keys) and serve the
    /// segment wire on `listener` until `stop`, hot-reloading the identity
    /// whenever its certificate, private key, or CA files change on disk.
    pub async fn serve(self, listener: TcpListener, stop: CancellationToken) -> io::Result<()> {
        let connection_limit = connection_limit()?;
        self.sync_mode.install();
        let reloading = Arc::new(ReloadingIdentity::load(
            self.certificate.clone(),
            self.private_key.clone(),
            self.ca.clone(),
        )?);
        let identity = reloading.current();
        let (id, cell) = validate_identity(&self, &identity)?;
        let _ = reloading.acceptor()?;
        let keeper = logkeeper_contract::KeeperId(id.0);
        let segments = open_store(&self, &reloading, &cell)?;
        segments.set_draining(self.draining);

        let mut background = JoinSet::new();
        start_reload(self.identity_reload_ms, &reloading, &stop, &mut background);
        start_drain_signal(&segments, &stop, &mut background)?;
        start_hints(&self, keeper, &listener, &segments, &stop, &mut background).await?;
        metrics::start_metrics(self.metrics_listen, &segments, &stop, &mut background).await?;

        let service = Arc::new(KeeperService(segments)) as Arc<dyn SegmentService>;
        accept_connections(&listener, &reloading, &service, &cell, &stop, &mut background, connection_limit).await
    }
}

fn validate_identity(config: &Config, identity: &NodeIdentity) -> io::Result<(KeeperId, CellId)> {
    let id = KeeperId(config.keeper.as_u128());
    if identity.node() != id || !identity.is_keeper() {
        return Err(invalid("configured keeper does not match its certificate"));
    }
    let cell = identity.caller().scope.cell.clone();
    if let Some(hints) = &config.hints
        && hints.cell != cell.as_str()
    {
        return Err(invalid("hints.cell must equal the certificate's cell"));
    }
    Ok((id, cell))
}

fn open_store(
    config: &Config,
    reloading: &Arc<ReloadingIdentity>,
    cell: &CellId,
) -> io::Result<Arc<SegmentStore>> {
    Ok(Arc::new(SegmentStore::open(
        &config.data.join("segments"),
        StoreSettings {
            identity: KeeperIdentity::signed(
                config.zone.clone(),
                Some(cell.clone()),
                Arc::clone(reloading) as Arc<dyn IdentitySigner>,
                Arc::clone(reloading) as Arc<dyn IdentityVerifier>,
            ),
            quiet_ms: config.quiet_ms,
            capacity: config.capacity,
            expiry_ms: config.segment_expiry_secs.saturating_mul(1000),
        },
    )?))
}

fn start_reload(
    identity_reload_ms: u64,
    reloading: &Arc<ReloadingIdentity>,
    stop: &CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
) {
    let reloading = Arc::clone(reloading);
    let stop = stop.clone();
    let period = Duration::from_millis(identity_reload_ms.max(10));
    background.spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return Ok::<_, io::Error>(()),
                () = tokio::time::sleep(period) => {
                    let _ = reloading.reload();
                }
            }
        }
    });
}

/// SCALE-v1.1 S7: `SIGUSR1` puts the keeper into draining, once and for
/// the life of the process (restart without `draining` to take new
/// segments again).
#[cfg(unix)]
fn start_drain_signal(
    segments: &Arc<SegmentStore>,
    stop: &CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
) -> io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut drain = signal(SignalKind::user_defined1())?;
    let segments = Arc::clone(segments);
    let stop = stop.clone();
    background.spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return Ok::<_, io::Error>(()),
                received = drain.recv() => {
                    if received.is_none() {
                        return Ok(());
                    }
                    if !segments.draining() {
                        eprintln!("logkeeper keeper: SIGUSR1: draining; new segments are refused, held ones are served");
                    }
                    segments.set_draining(true);
                }
            }
        }
    });
    Ok(())
}

#[cfg(not(unix))]
fn start_drain_signal(
    _segments: &Arc<SegmentStore>,
    _stop: &CancellationToken,
    _background: &mut JoinSet<io::Result<()>>,
) -> io::Result<()> {
    Ok(())
}

async fn start_hints(
    config: &Config,
    keeper: KeeperId,
    listener: &TcpListener,
    segments: &Arc<SegmentStore>,
    stop: &CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
) -> io::Result<()> {
    if let Some(hints) = config.hints.clone() {
        use hints::Advertiser;
        use logkeeper_net::S3Objects;
        use logkeeper_proto::HintState;
        enum Destination {
            S3(S3Objects),
            Directory(std::path::PathBuf),
        }
        let (destination, address) = match (&hints.bucket, &hints.directory, hints.advertise) {
            (Some(bucket), None, Some(address)) => {
                let bucket = bucket.strip_prefix("s3://")
                    .filter(|bucket| !bucket.is_empty() && !bucket.contains('/'))
                    .ok_or_else(|| invalid("hints.bucket must be s3://<bucket>"))?;
                (Destination::S3(S3Objects::from_env(bucket.to_owned()).await), address)
            }
            (None, Some(directory), None) => {
                let address = listener.local_addr()?;
                if !directory.is_absolute() || !address.ip().is_loopback() {
                    return Err(invalid("hints.directory requires an absolute path and a loopback listener"));
                }
                (Destination::Directory(directory.clone()), address.to_string())
            }
            _ => return Err(invalid("a keeper hint requires either a bucket and advertise address or a file directory")),
        };
        let mut advertiser = Advertiser {
            cell: hints.cell,
            keeper,
            zone: config.zone.clone(),
            address,
            state: HintState::Active,
            ttl_ms: hints.ttl_secs.max(3).saturating_mul(1000),
            capacity: config.capacity,
            depth: 0,
        };
        let segments = Arc::clone(segments);
        let stop = stop.clone();
        background.spawn(async move {
            let period = Duration::from_millis(advertiser.ttl_ms / 3);
            loop {
                let now_ms = u64::try_from(logkeeper_keeper::wall_us() / 1000).unwrap_or(0);
                match &destination {
                    Destination::Directory(directory) => {
                        let hint = advertiser.hint(&segments, now_ms);
                        hints::publish_local(directory, &advertiser.cell, &hint, now_ms).await?;
                    }
                    Destination::S3(store) => {
                        let _ = advertiser.round(store, &segments, now_ms).await;
                    }
                }
                tokio::select! {
                    () = stop.cancelled() => return Ok::<_, io::Error>(()),
                    () = tokio::time::sleep(period) => {}
                }
            }
        });
    }
    Ok(())
}

async fn accept_connections(
    listener: &TcpListener,
    reloading: &ReloadingIdentity,
    service: &Arc<dyn SegmentService>,
    cell: &CellId,
    stop: &CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
    connection_limit: usize,
) -> io::Result<()> {
    let mut connections = JoinSet::new();
    let result = loop {
        tokio::select! {
            () = stop.cancelled() => break Ok(()),
            Some(done) = background.join_next(), if !background.is_empty() => {
                match done {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => break Err(error),
                    Err(error) => break Err(io::Error::other(error)),
                }
            }
            _ = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept(), if connections.len() < connection_limit => {
                let Ok((socket, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let Ok(acceptor) = reloading.acceptor() else {
                    continue;
                };
                let service = Arc::clone(service);
                let cell = cell.clone();
                connections.spawn(async move {
                    let _ = serve_connection(socket, acceptor, &cell, service).await;
                });
            }
        }
    };
    connections.shutdown().await;
    background.shutdown().await;
    result
}

#[cfg(test)]
mod serve_tests;
