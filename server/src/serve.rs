//! The keeper process's serving loop (SPEC §2): its [`Config`], the
//! segment store it opens, the identity reload, hint and metrics tasks, and
//! the accept loop that hands each connection to
//! `logkeeper_net::serve_connection` with the store as its
//! [`SegmentService`] ([`KeeperService`]).
//!
//! TLS, certificates and connections are `logkeeper-net`'s; the state
//! machine and its store are `logkeeper-keeper`'s.

use std::{
    io,
    net::SocketAddr,
    sync::Arc,
    task::Poll,
    time::Duration,
};

use logkeeper_contract::{CellId, IdentitySigner, IdentityVerifier, KeeperId};
use logkeeper_keeper::{KeeperIdentity, SegmentStore, StoreSettings};
use logkeeper_net::{
    Family, NodeIdentity, ReloadingIdentity, SegmentService, Standing, TransportBudget, Validity,
    serve_connection,
};
use logkeeper_proto::{addresses_encodable, canonical_addresses};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

use crate::{
    config::Config, forwarding, forwarding::PoolDemand, hints, membership::Membership, metrics,
    service::KeeperService,
};

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

impl Config {
    /// Open the segment store (ciphertext only, zero keys) and serve the
    /// segment wire on every one of `listeners` ([`Config::bind`]: `listen`,
    /// dual-stack for `[::]`, then `extra_listen`) until `stop`, hot-reloading the identity
    /// whenever its certificate, private key, or CA files change on disk
    /// (SPEC §7.2). The host renews the certificate; the keeper reports where
    /// it stands (SPEC §7.3).
    pub async fn serve(
        self,
        listeners: Vec<TcpListener>,
        stop: CancellationToken,
    ) -> io::Result<()> {
        if listeners.is_empty() {
            return Err(invalid("a keeper serves at least one listener"));
        }
        let budget = TransportBudget::from_mib(self.in_flight_memory_mib)?;
        let metrics = metrics::bind(
            self.metrics_listen,
            self.metrics_bearer_token_file.as_deref(),
        )
        .await?;
        let reloading = Arc::new(ReloadingIdentity::load(
            self.certificate.clone(),
            self.private_key.clone(),
            self.ca.clone(),
        )?);
        let identity = reloading.current();
        let (_, cell) = validate_identity(&self, &identity)?;
        let _ = reloading.acceptor()?;
        if self.advance_directory.is_some() && self.hints.is_none() {
            return Err(invalid("advance_directory requires keeper hints"));
        }
        let demand = self
            .advance_directory
            .as_ref()
            .map(|config| PoolDemand::new(config, &cell))
            .transpose()?;
        let segments = open_store(&self, &reloading, &cell, demand.clone())?;
        segments.set_draining(self.draining);

        let mut background = JoinSet::new();
        start_identity(self.identity_reload_ms, &reloading, &stop, &mut background);
        start_owner_maintenance(&segments, &stop, &mut background);
        start_hold_release(&segments, &stop, &mut background);
        start_drain_signal(&segments, &stop, &mut background)?;
        let forwarding_metrics = Arc::new(metrics::ForwardingMetrics::default());
        start_hints(
            &self,
            &cell,
            &reloading,
            &listeners,
            &segments,
            demand,
            &forwarding_metrics,
            &stop,
            &mut background,
        )
        .await?;
        metrics::start_metrics(
            metrics,
            &segments,
            &reloading,
            forwarding_metrics,
            &stop,
            &mut background,
        );

        let service = Arc::new(KeeperService { store: segments }) as Arc<dyn SegmentService>;
        accept_connections(
            &listeners,
            &reloading,
            &service,
            &cell,
            &stop,
            &mut background,
            &budget,
        )
        .await
    }
}

fn start_owner_maintenance(
    segments: &Arc<SegmentStore>,
    stop: &CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
) {
    let segments = Arc::clone(segments);
    let stop = stop.clone();
    background.spawn(async move {
        loop {
            let at = segments.owner_maintenance_deadline();
            let due = async {
                if let Some(at) = at {
                    let delay = at.saturating_sub(logkeeper_keeper::wall_us()).max(0) as u64;
                    tokio::time::sleep(Duration::from_micros(delay)).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                () = stop.cancelled() => return Ok(()),
                () = segments.owner_maintenance_changed().notified() => continue,
                () = due => {}
            }
            let segments = Arc::clone(&segments);
            if let Err(error) =
                tokio::task::spawn_blocking(move || segments.maintain_owner_advances())
                    .await
                    .map_err(io::Error::other)?
            {
                eprintln!("logkeeper keeper: owner advance maintenance failed: {error}");
            }
        }
    });
}

/// When the keeper stops serving, end every held read at once rather than
/// at its bound: each decides again and a later hold is refused as stopping.
fn start_hold_release(
    segments: &Arc<SegmentStore>,
    stop: &CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
) {
    let segments = Arc::clone(segments);
    let stop = stop.clone();
    background.spawn(async move {
        stop.cancelled().await;
        segments.end_holds();
        Ok(())
    });
}

fn validate_identity(config: &Config, identity: &NodeIdentity) -> io::Result<(KeeperId, CellId)> {
    let id = KeeperId(config.keeper.as_u128());
    if identity.node().0 != id.0 || !identity.is_keeper() {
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
    demand: Option<Arc<PoolDemand>>,
) -> io::Result<Arc<SegmentStore>> {
    let store = SegmentStore::open(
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
    )?;
    let store = match demand {
        Some(demand) => store.with_owner_feed_demand(move |signal| demand.observe(signal)),
        None => store,
    };
    Ok(Arc::new(store))
}

/// SPEC §7.2–§7.3: reload the identity whenever its files change, and log
/// where its certificate stands each time that changes, and each distinct
/// refused reload once. A refused reload keeps the current certificate: a
/// credential or issuer error never stops the keeper (EG2), and an invalid
/// certificate is never presented nor signed with (`ReloadingIdentity`).
fn start_identity(
    identity_reload_ms: u64,
    reloading: &Arc<ReloadingIdentity>,
    stop: &CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
) {
    let reloading = Arc::clone(reloading);
    let stop = stop.clone();
    let period = Duration::from_millis(identity_reload_ms.max(10));
    background.spawn(async move {
        let mut standing = None;
        let mut refused: Option<String> = None;
        loop {
            match reloading.reload() {
                Ok(true) => {
                    refused = None;
                    let validity = reloading.validity();
                    eprintln!(
                        "logkeeper keeper: installed a renewed certificate, valid until {} (Unix ms)",
                        validity.not_after_ms,
                    );
                }
                Ok(false) => {}
                Err(error) => {
                    let message = error.to_string();
                    if refused.as_deref() != Some(message.as_str()) {
                        eprintln!("logkeeper keeper: kept the current certificate, refused a reload: {message}");
                        refused = Some(message);
                    }
                }
            }
            let validity = reloading.validity();
            let now_ms = u64::try_from(logkeeper_keeper::wall_us() / 1000).unwrap_or(0);
            let current = validity.standing(now_ms);
            if standing != Some(current) {
                report_standing(current, validity, now_ms);
                standing = Some(current);
            }
            tokio::select! {
                () = stop.cancelled() => return Ok::<_, io::Error>(()),
                () = tokio::time::sleep(match current {
                    Standing::Valid => Duration::from_millis(validity.renew_at_ms().saturating_sub(now_ms)),
                    Standing::Invalid => period,
                    _ => period.min(Duration::from_millis(validity.remaining_ms(now_ms).saturating_add(1))),
                }) => {}
            }
        }
    });
}

fn report_standing(standing: Standing, validity: Validity, now_ms: u64) {
    let left_s = validity.remaining_ms(now_ms) / 1000;
    match standing {
        Standing::Valid => eprintln!("logkeeper keeper: certificate valid, {left_s} s left"),
        Standing::RenewalDue => {
            eprintln!("logkeeper keeper: certificate renewal due, {left_s} s left");
        }
        Standing::Expiring => eprintln!(
            "logkeeper keeper: certificate expiring, {left_s} s left: renewal keeps failing; \
             once it expires the keeper refuses every handshake and signs nothing"
        ),
        Standing::Invalid => eprintln!(
            "logkeeper keeper: certificate not valid now (valid {} to {} Unix ms): \
             refusing every handshake and signing nothing until a renewal is installed",
            validity.not_before_ms, validity.not_after_ms,
        ),
    }
}

/// `SIGUSR1` puts the keeper into draining, once and for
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

#[allow(clippy::too_many_arguments)]
async fn start_hints(
    config: &Config,
    cell: &CellId,
    identity: &Arc<ReloadingIdentity>,
    listeners: &[TcpListener],
    segments: &Arc<SegmentStore>,
    demand: Option<Arc<PoolDemand>>,
    forwarding_metrics: &Arc<metrics::ForwardingMetrics>,
    stop: &CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
) -> io::Result<()> {
    if let Some(hints) = config.hints.clone() {
        use hints::{Advertiser, FileObjects};
        use logkeeper_net::S3Objects;
        let (objects, addresses, local): (Arc<dyn logkeeper_proto::Objects>, Vec<String>, _) =
            match (&hints.bucket, &hints.directory, hints.advertise) {
                (Some(bucket), None, advertise) if !advertise.is_empty() => {
                    let bucket = bucket
                        .strip_prefix("s3://")
                        .filter(|bucket| !bucket.is_empty() && !bucket.contains('/'))
                        .ok_or_else(|| invalid("hints.bucket must be s3://<bucket>"))?;
                    (
                        Arc::new(S3Objects::from_env_default_https(bucket.to_owned()).await),
                        advertise,
                        false,
                    )
                }
                (None, Some(directory), advertise) if advertise.is_empty() => {
                    // A loopback keeper advertises each of its listeners,
                    // `::1` as well as `127.0.0.1`.
                    let addresses = listeners
                        .iter()
                        .map(TcpListener::local_addr)
                        .collect::<io::Result<Vec<SocketAddr>>>()?;
                    if !directory.is_absolute()
                        || !addresses.iter().all(|address| address.ip().is_loopback())
                    {
                        return Err(invalid(
                            "hints.directory requires an absolute path and loopback listeners",
                        ));
                    }
                    (
                        Arc::new(FileObjects(directory.clone())),
                        addresses.iter().map(SocketAddr::to_string).collect(),
                        true,
                    )
                }
                _ => {
                    return Err(invalid(
                        "a keeper hint requires either a bucket and advertise addresses or a file directory",
                    ));
                }
            };
        let addresses = canonical_addresses(addresses);
        if !addresses_encodable(&addresses) {
            return Err(invalid(
                "hints.advertise takes 1 to 16 distinct non-empty host:port addresses",
            ));
        }
        let keeper = KeeperId(identity.node().0);
        let drift_ms = config
            .advance_directory
            .as_ref()
            .map_or(0, |directory| directory.drift_ms);
        let mut advertiser = Advertiser {
            cell: cell.clone(),
            keeper,
            zone: config.zone.clone(),
            addresses,
            ttl_ms: hints.ttl_secs.max(3).saturating_mul(1000),
            drift_ms,
            capacity: config.capacity,
            depth: 0,
        };
        let period = Duration::from_millis(advertiser.ttl_ms / 3);
        if drift_ms >= advertiser.ttl_ms {
            return Err(invalid(
                "keeper clock drift must be shorter than the advertisement TTL",
            ));
        }
        let (published, presence) = watch::channel(None);
        if let Some(demand) = &demand {
            let routing = forwarding::start(
                segments.clone(),
                forwarding_metrics.clone(),
                demand.clone(),
                stop.clone(),
                background,
            );
            let membership = Membership::open(
                objects.clone(),
                identity.clone(),
                demand.clone(),
                routing,
                segments,
                Family::of(config.listen.ip()),
            )?;
            let segments = segments.clone();
            let stop = stop.clone();
            background.spawn(async move {
                stop.run_until_cancelled(membership.run(segments, presence, period))
                    .await
                    .unwrap_or(Ok(()))
            });
        }
        let segments = Arc::clone(segments);
        let stop = stop.clone();
        let identity = identity.clone();
        background.spawn(async move {
            loop {
                let now_ms = u64::try_from(logkeeper_keeper::wall_us() / 1000).unwrap_or(0);
                let result = if local {
                    let runtime = tokio::runtime::Handle::current();
                    let objects = objects.clone();
                    let segments = segments.clone();
                    let identity = identity.clone();
                    let published = published.clone();
                    let (returned, result) = tokio::task::spawn_blocking(move || {
                        let result = runtime.block_on(advertiser.round(
                            objects.as_ref(),
                            &segments,
                            now_ms,
                            identity.as_ref(),
                            identity.as_ref(),
                            &published,
                        ));
                        (advertiser, result)
                    })
                    .await
                    .map_err(io::Error::other)?;
                    advertiser = returned;
                    result
                } else {
                    advertiser
                        .round(
                            objects.as_ref(),
                            &segments,
                            now_ms,
                            identity.as_ref(),
                            identity.as_ref(),
                            &published,
                        )
                        .await
                };
                if let Err(error) = result {
                    eprintln!("logkeeper keeper: hint renewal failed: {error:?}");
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

/// The next connection on any of `listeners`, polling them round-robin from
/// `next` so a busy listener does not starve the others. Cancel safe.
async fn accept_any(
    listeners: &[TcpListener],
    next: &mut usize,
) -> io::Result<(TcpStream, SocketAddr)> {
    std::future::poll_fn(|cx| {
        let count = listeners.len();
        for offset in 0..count {
            let at = (*next + offset) % count;
            if let Poll::Ready(accepted) = listeners[at].poll_accept(cx) {
                *next = (at + 1) % count;
                return Poll::Ready(accepted);
            }
        }
        Poll::Pending
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn accept_connections(
    listeners: &[TcpListener],
    reloading: &ReloadingIdentity,
    service: &Arc<dyn SegmentService>,
    cell: &CellId,
    stop: &CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
    budget: &TransportBudget,
) -> io::Result<()> {
    let mut connections = JoinSet::new();
    let mut next = 0;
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
            accepted = accept_any(listeners, &mut next) => {
                let socket = match accepted {
                    Ok((socket, _)) => socket,
                    Err(error) => {
                        eprintln!("logkeeper keeper: accept failed: {error}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let acceptor = match reloading.acceptor() {
                    Ok(acceptor) => acceptor,
                    Err(error) => {
                        eprintln!("logkeeper keeper: could not serve peer: {error}");
                        continue;
                    }
                };
                let service = Arc::clone(service);
                let cell = cell.clone();
                let budget = budget.clone();
                connections.spawn(async move {
                    if let Err(error) = serve_connection(socket, acceptor, &cell, service, &budget).await {
                        eprintln!("logkeeper keeper: refused connection: {error}");
                    }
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
