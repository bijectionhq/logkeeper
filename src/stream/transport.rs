//! Mutually authenticated keeper TCP connections.
use std::{
    collections::{BTreeMap, HashSet},
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use futures::{StreamExt, stream::FuturesOrdered};
use journal_contract::BoxFuture;
use parking_lot::Mutex;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc},
    task::JoinSet,
    time::{Instant as TokioInstant, sleep, timeout},
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector,
    client::TlsStream,
    rustls::{
        self, CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig,
        SignatureScheme,
        client::{
            danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
            verify_server_cert_signed_by_trust_anchor,
        },
        crypto::{WebPkiSupportedAlgorithms, ring, verify_tls12_signature, verify_tls13_signature},
        pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
        server::{ParsedCertificate, WebPkiClientVerifier},
        version::TLS13,
    },
};
use tokio_util::sync::CancellationToken;
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

use super::{
    codec::{
        PreparedReply, decode_reply, decode_request, invalid, read_frame,
        request_write::{MeasuredRequest, RequestWrite},
    },
    keeper::{BufferedReply, History, Keeper, Limits, Scrub},
    traffic::Traffic,
    wire::*,
};

mod timed_original;
pub use crate::stream::keeper::durability::SyncMode;
pub use timed_original::ClockConfig;

const ALPN: &[u8] = b"logkeeper-stream-v3";
const KEEPER_URI: &str = "urn:logkeeper:keeper:";
const CLIENT_URI: &str = "urn:logkeeper:client:";
const CONNECTIONS: usize = 256;
const ROUTE_CONNECTIONS: usize = 64;
const TAKEOVER_CONNECTIONS: usize = 16;
const BACKGROUND_CONNECTIONS: usize = 16;
const IDLE_CHANNELS: usize = 16;
const IDLE_GRACE: Duration = Duration::from_millis(250);
const FRAME_TIMEOUT: Duration = Duration::from_secs(60);
/// Frames a keeper connection decides concurrently and answers in order.
const SERVER_PIPELINE: usize = 64;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub ca: PathBuf,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub keeper: uuid::Uuid,
    pub listen: SocketAddr,
    /// Where the keeper serves Prometheus text at `/metrics` over plain HTTP,
    /// normally loopback for a node-local agent (section 12.3).
    #[serde(default)]
    pub metrics_listen: Option<SocketAddr>,
    pub data: PathBuf,
    pub zone: String,
    pub tls: Credentials,
    pub clients: Vec<String>,
    pub writers: Vec<String>,
    /// Read-only keeper routes for independently verifying publication repair.
    #[serde(default)]
    pub publication_peers: Option<PublicationPeers>,
    pub limits: Limits,
    /// The keeper's history keys. Every keeper signs its committed heads.
    pub history: HistoryConfig,
    /// The timed-original clock mount, on a keeper that stages originals.
    pub clock: Option<ClockConfig>,
    /// How durable writes reach stable storage: `"full"` (the default, and the
    /// only mode accepted in production builds). Test builds (`testing`) also
    /// accept `"fsync"`, which on Apple platforms skips `F_FULLFSYNC`.
    #[serde(default)]
    pub sync_mode: SyncMode,
    /// The background scrub of acknowledged data: on by default at 32 MiB/s,
    /// one pass a day. It reports damage and changes no data.
    #[serde(default)]
    pub scrub: Scrub,
}

pub use crate::stream::keeper::kernel::IdentityClass;

/// Keeper configuration for kernel dispatch, with a separate custody ACL.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelConfig {
    #[serde(flatten)]
    pub keeper: Config,
    #[serde(default)]
    pub repairers: Vec<String>,
}

impl KernelConfig {
    pub fn read(path: &Path) -> io::Result<Self> {
        let config: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        config.validate_identities()?;
        Ok(config)
    }

    fn validate_identities(&self) -> io::Result<()> {
        if self
            .keeper
            .clients
            .iter()
            .chain(&self.keeper.writers)
            .chain(&self.repairers)
            .any(|uri| !valid_client_uri(uri))
        {
            return Err(invalid("invalid authorized client URI"));
        }
        if self
            .repairers
            .iter()
            .any(|uri| self.keeper.writers.contains(uri))
        {
            return Err(invalid(
                "a principal cannot be both a writer and a repairer",
            ));
        }
        Ok(())
    }

    /// Resolve the ACL against the certificate already authenticated by mTLS.
    pub fn authenticate(
        &self,
        certificate: &CertificateDer<'_>,
    ) -> io::Result<(journal_history::kernel::IdentityId, IdentityClass)> {
        let identity = client_identity(certificate)?;
        let uri = identity.as_str();
        let writes = self.keeper.writers.iter().any(|entry| entry == uri);
        let repairs = self.repairers.iter().any(|entry| entry == uri);
        let class = match (writes, repairs) {
            (true, false) => IdentityClass::Writer,
            (false, true) => IdentityClass::Repairer,
            (false, false) if self.keeper.clients.iter().any(|entry| entry == uri) => {
                IdentityClass::Client
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "unauthorized keeper client",
                ));
            }
        };
        Ok((identity_id(&identity), class))
    }
}

/// Bind the ballot to the authenticated URI SAN across certificate renewals.
pub fn identity_id(identity: &Identity) -> journal_history::kernel::IdentityId {
    use sha2::{Digest, Sha256};

    let mut digest = Sha256::new();
    digest.update(b"logkeeper/transport/identity/v1\0");
    digest.update(identity.as_str().as_bytes());
    digest.finalize().into()
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationPeers {
    pub url: String,
    pub tls: Credentials,
}

/// The keeper's Ed25519 history keys as PKCS#8 files, newest last. Older keys
/// stay while a chain still names them (section 4.10).
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryConfig {
    pub keys: Vec<PathBuf>,
}

impl HistoryConfig {
    fn signers(&self, tls_public_key: &[u8]) -> io::Result<Vec<journal_history::Signer>> {
        let mut signers = Vec::new();
        for path in &self.keys {
            let metadata = std::fs::metadata(path)?;
            if !metadata.is_file() || metadata.len() > 256 {
                return Err(invalid("invalid history key file"));
            }
            let signer = journal_history::Signer::from_pkcs8(&std::fs::read(path)?)
                .map_err(|_| invalid("invalid history Ed25519 key"))?;
            if signer.public_key().as_slice() == tls_public_key {
                return Err(invalid("history and TLS keys must be independent"));
            }
            signers.push(signer);
        }
        Ok(signers)
    }
}

impl Config {
    pub fn read(path: &Path) -> io::Result<Self> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    pub async fn serve(self, listener: TcpListener, stop: CancellationToken) -> io::Result<()> {
        self.run(listener, stop, None).await
    }

    /// Serve with an in-process timed-original clock and its attestation
    /// public key in place of the `clock` mount, for test harnesses.
    #[cfg(feature = "testing")]
    pub(crate) async fn serve_with_clock(
        self,
        listener: TcpListener,
        stop: CancellationToken,
        clock: Arc<dyn crate::stream::timed::TimedOriginalClock>,
        attestation: [u8; 32],
    ) -> io::Result<()> {
        self.run(listener, stop, Some((clock, attestation))).await
    }

    async fn run(
        self,
        listener: TcpListener,
        stop: CancellationToken,
        mounted: Option<(Arc<dyn crate::stream::timed::TimedOriginalClock>, [u8; 32])>,
    ) -> io::Result<()> {
        self.sync_mode.install();
        let id = KeeperId(self.keeper.as_u128());
        let (acceptor, tls_public_key) = self.tls.server(id)?;
        if self.zone.is_empty()
            || self
                .clients
                .iter()
                .chain(&self.writers)
                .any(|uri| !valid_client_uri(uri))
        {
            return Err(invalid("invalid keeper zone or authorized client URI"));
        }
        let metrics = match self.metrics_listen {
            Some(address) => Some(TcpListener::bind(address).await?),
            None => None,
        };
        let clients: Arc<HashSet<String>> = Arc::new(self.clients.into_iter().collect());
        let writers: Arc<HashSet<String>> = Arc::new(self.writers.into_iter().collect());
        let publication_peers = self.publication_peers.as_ref().map(|peers| {
            let routes = parse_journal_url(&peers.url)?;
            let transport = TcpTransport::new(
                &peers.tls,
                routes.into_iter().map(|(keeper, address)| (keeper, address.to_owned())),
                Duration::from_secs(2),
            )?;
            let principal = transport.identity.as_str();
            if !clients.contains(principal) || writers.contains(principal) {
                return Err(invalid("publication peers require a registered read-only client"));
            }
            Ok(Arc::new(transport))
        }).transpose()?;
        let runtime = tokio::runtime::Handle::current();
        let zone = self.zone.clone();
        let (keeper, enrollment) = tokio::task::spawn_blocking(move || {
            let signers = self.history.signers(&tls_public_key)?;
            let history_keys: Vec<[u8; 32]> = signers
                .iter()
                .map(journal_history::Signer::public_key)
                .collect();
            let (clock, attestation) = match (mounted, self.clock) {
                (Some((clock, attestation)), _) => (Some(clock), Some(attestation)),
                (None, Some(clock)) => {
                    let (clock, attestation) =
                        clock.load(id, &tls_public_key, &history_keys, runtime)?;
                    (Some(clock), Some(attestation))
                }
                (None, None) => (None, None),
            };
            let newest = signers
                .last()
                .ok_or_else(|| invalid("a keeper needs a history key"))?;
            let enrollment = Arc::new(super::journal::enrollment(id, newest, attestation, &zone)?);
            // History refuses an attestation key equal to a history key.
            let history = History::new(signers, attestation)?;
            let policy = Arc::new(|_: &Identity, _: StreamId, _: Epoch| true);
            let keeper = match clock {
                Some(clock) => {
                    Keeper::open_with_clock(&self.data, id, self.limits, history, policy, clock)
                }
                None => Keeper::open(&self.data, id, self.limits, history),
            }?;
            keeper.start_scrub(self.scrub)?;
            Ok::<_, io::Error>((keeper, enrollment))
        })
        .await??;
        // Aborted with the keeper if serving ends early; drained after `stop`.
        let exporter = metrics.map(|listener| {
            tokio_util::task::AbortOnDropHandle::new(tokio::spawn(
                keeper.clone().serve_metrics(listener, stop.clone()),
            ))
        });
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                _ = stop.cancelled() => break,
                result = tasks.join_next(), if !tasks.is_empty() => {
                    if let Some(Err(error)) = result { return Err(error.into()); }
                }
                connection = listener.accept(), if tasks.len() < CONNECTIONS => {
                    let (socket, _) = connection?;
                    let acceptor = acceptor.clone();
                    let keeper = keeper.clone();
                    let clients = Arc::clone(&clients);
                    let writers = Arc::clone(&writers);
                    let enrollment = Arc::clone(&enrollment);
                    let publication_peers = publication_peers.clone();
                    tasks.spawn(async move {
                        let _ = serve_connection(
                            socket, acceptor, clients, writers, keeper, enrollment, publication_peers,
                        )
                        .await;
                    });
                }
            }
        }
        tasks.shutdown().await;
        if let Some(exporter) = exporter {
            let _ = exporter.await;
        }
        Ok(())
    }
}

async fn serve_connection(
    socket: TcpStream,
    acceptor: TlsAcceptor,
    clients: Arc<HashSet<String>>,
    writers: Arc<HashSet<String>>,
    keeper: Keeper,
    enrollment: Arc<Reply>,
    publication_peers: Option<Arc<TcpTransport>>,
) -> io::Result<()> {
    socket.set_nodelay(true)?;
    let channel = timeout(FRAME_TIMEOUT, acceptor.accept(socket)).await??;
    let (_, peer) = channel.get_ref();
    let leaf = leaf(peer.peer_certificates())?;
    let identity = client_identity(leaf)?;
    let can_read = clients.contains(identity.as_str());
    let can_write = writers.contains(identity.as_str());
    if peer.alpn_protocol() != Some(ALPN) || (!can_read && !can_write) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unauthorized keeper client",
        ));
    }
    let access = Access {
        keeper,
        identity,
        can_read,
        can_write,
        enrollment,
        publication_peers,
    };
    // Pipeline frames: decide them concurrently, so the keeper can group them into one
    // round, and write the replies in frame order.
    let (mut read, mut write) = tokio::io::split(channel);
    let (queue, mut frames) = mpsc::channel(SERVER_PIPELINE);
    let receive = async {
        loop {
            let frame = timeout(FRAME_TIMEOUT, read_frame(&mut read)).await??;
            if queue.send(decode_request(frame)?).await.is_err() {
                return Ok::<_, io::Error>(());
            }
        }
    };
    let send = async {
        let mut running = FuturesOrdered::new();
        let mut open = true;
        loop {
            tokio::select! {
                request = frames.recv(), if open && running.len() < SERVER_PIPELINE => match request {
                    Some(request) => running.push_back(access.answer(request)),
                    None => open = false,
                },
                Some(reply) = running.next(), if !running.is_empty() => {
                    let reply = reply?;
                    let frame = PreparedReply::new(&reply.reply)?;
                    timeout(FRAME_TIMEOUT, frame.write(&mut write)).await??;
                }
                else => return Ok::<_, io::Error>(()),
            }
        }
    };
    tokio::try_join!(receive, send)?;
    Ok(())
}

struct Access {
    keeper: Keeper,
    identity: Identity,
    can_read: bool,
    can_write: bool,
    /// This keeper's answer to `Enrollment`, fixed at startup.
    enrollment: Arc<Reply>,
    publication_peers: Option<Arc<TcpTransport>>,
}

impl Access {
    fn allowed(&self, request: &Request) -> bool {
        match request {
            Request::Read { .. }
            | Request::Check { .. }
            | Request::HeadShare { .. }
            | Request::Chain { .. }
            | Request::Leaves { .. }
            | Request::Path { .. }
            | Request::Consistency { .. } => self.can_read,
            // Public keys and a zone: any authorized client may build a roster.
            Request::Enrollment => self.can_read || self.can_write,
            // Listing exposes every stream ID on the keeper, so only writers may enumerate.
            Request::List { .. } | Request::Damaged { .. } => self.can_write,
            Request::FinishPublication { .. } => self.can_write && self.publication_peers.is_some(),
            Request::Envelope(_) => false,
            _ => self.can_write,
        }
    }

    async fn corroborate_publication(&self, request: &mut Request) -> bool {
        let Request::FinishPublication { stream, published, .. } = request else {
            return true;
        };
        let (Some(peers), [share]) = (&self.publication_peers, published.shares.as_slice()) else {
            return false;
        };
        let publisher = share.keeper;
        let Ok(Reply::HeadShare(actual)) = peers.call(publisher, Request::HeadShare { stream: *stream }).await
        else {
            return false;
        };
        if actual.statement != published.statement
            || !matches!(actual.shares.as_slice(), [live] if live.keeper == publisher)
        {
            return false;
        }
        *published = actual;
        true
    }

    fn report_publication_capability(&self, reply: &mut Reply) {
        match reply {
            Reply::Checked(view) | Reply::Sealed { view, .. } => {
                view.can_finish_publication &= self.can_write && self.publication_peers.is_some();
            }
            Reply::Envelope(replies) => {
                for reply in replies {
                    self.report_publication_capability(reply);
                }
            }
            _ => {}
        }
    }

    /// Authorize each request of an envelope separately and submit the admitted ones together.
    async fn answer(&self, mut request: Request) -> io::Result<BufferedReply> {
        let failed = |error| io::Error::other(format!("{error:?}"));
        if matches!(request, Request::Enrollment) && self.allowed(&request) {
            return Ok((*self.enrollment).clone().into());
        }
        let Request::Envelope(requests) = request else {
            return if self.allowed(&request) && self.corroborate_publication(&mut request).await {
                self.keeper
                    .call_buffered(&self.identity, request)
                    .await
                    .map(|mut answer| {
                        self.report_publication_capability(&mut answer.reply);
                        answer
                    })
                    .map_err(failed)
            } else {
                Ok(Reply::Refused(Refusal::Unauthorized).into())
            };
        };
        let mut replies = vec![Some(Reply::Refused(Refusal::Unauthorized)); requests.len()];
        let (positions, admitted): (Vec<_>, Vec<_>) = requests
            .into_iter()
            .enumerate()
            .filter(|(_, request)| {
                self.allowed(request) && !matches!(request, Request::FinishPublication { .. })
            })
            .unzip();
        if admitted.is_empty() {
            return Ok(Reply::Envelope(replies.into_iter().flatten().collect()).into());
        }
        let mut answer = self
            .keeper
            .call_buffered(&self.identity, Request::Envelope(admitted))
            .await
            .map_err(failed)?;
        self.report_publication_capability(&mut answer.reply);
        let Reply::Envelope(decided) = &mut answer.reply else {
            return Err(invalid("keeper refused an envelope"));
        };
        if decided.len() != positions.len() {
            return Err(invalid("keeper envelope reply mismatch"));
        }
        for (position, reply) in positions.into_iter().zip(decided.drain(..)) {
            replies[position] = Some(reply);
        }
        answer.reply = Reply::Envelope(replies.into_iter().flatten().collect());
        Ok(answer)
    }
}

pub(super) type Channel = TlsStream<TcpStream>;

mod mux;

/// Requests at least this large use pooled exclusive connections, so that a large
/// record never delays the small requests coalesced on the shared connection.
const SHARED_REQUEST_BYTES: usize = 1024 * 1024;

struct Route {
    keeper: KeeperId,
    address: String,
    shared: mux::Mux,
    takeover_shared: mux::Mux,
    idle: Arc<Mutex<Idle>>,
    connections: Semaphore,
    takeover: Semaphore,
    background: Semaphore,
}

struct Idle {
    channels: Vec<(TokioInstant, Channel)>,
    pruning: bool,
}

impl Route {
    fn new(keeper: KeeperId, address: String, tls: &TlsConnector, deadline: Duration) -> Self {
        Self {
            shared: mux::Mux::new(keeper, address.clone(), tls.clone(), deadline),
            takeover_shared: mux::Mux::new(keeper, address.clone(), tls.clone(), deadline),
            keeper,
            address,
            idle: Arc::new(Mutex::new(Idle {
                channels: Vec::new(),
                pruning: false,
            })),
            connections: Semaphore::new(ROUTE_CONNECTIONS),
            takeover: Semaphore::new(TAKEOVER_CONNECTIONS),
            background: Semaphore::new(BACKGROUND_CONNECTIONS),
        }
    }

    fn recycle(&self, channel: Channel) {
        let mut idle = self.idle.lock();
        idle.channels.push((TokioInstant::now(), channel));
        if idle.channels.len() <= IDLE_CHANNELS || idle.pruning {
            return;
        }
        idle.pruning = true;
        let idle = Arc::downgrade(&self.idle);
        tokio::spawn(async move {
            loop {
                sleep(IDLE_GRACE).await;
                let Some(idle) = idle.upgrade() else { return };
                let mut idle = idle.lock();
                let excess = idle.channels.len().saturating_sub(IDLE_CHANNELS);
                let expired = idle
                    .channels
                    .partition_point(|(used, _)| used.elapsed() >= IDLE_GRACE);
                idle.channels.drain(..excess.min(expired));
                if idle.channels.len() <= IDLE_CHANNELS {
                    idle.pruning = false;
                    return;
                }
            }
        });
    }
}

pub struct TcpTransport {
    identity: Identity,
    tls: TlsConnector,
    routes: BTreeMap<KeeperId, Arc<Route>>,
    deadline: Duration,
    proximity: Arc<Mutex<Proximity>>,
}

/// Keepers nearest first: those whose first connection completed, in
/// completion order, then the others in route order.
struct Proximity {
    order: Vec<KeeperId>,
    measured: usize,
}

impl TcpTransport {
    /// Routes to keepers whose identities are already known, in order.
    pub fn new(
        credentials: &Credentials,
        routes: impl IntoIterator<Item = (KeeperId, String)>,
        deadline: Duration,
    ) -> io::Result<Self> {
        let (tls, identity) = credentials.client()?;
        let mut order = Vec::new();
        let mut table = BTreeMap::new();
        for (id, address) in routes {
            if id.0 == 0
                || table
                    .insert(id, Arc::new(Route::new(id, address, &tls, deadline)))
                    .is_some()
            {
                return Err(invalid("invalid or duplicate keeper route"));
            }
            order.push(id);
        }
        Ok(Self {
            identity,
            tls,
            routes: table,
            deadline,
            proximity: Arc::new(Mutex::new(Proximity { order, measured: 0 })),
        })
    }

    /// Routes to the named keepers of `journal_url`, spares included, and
    /// their IDs in URL order for [`Writer::new`](super::writer::Writer::new).
    /// The roster comes from the verified journal chain, so the URL is only
    /// an address book. Opening contacts no keeper: each one is connected in
    /// the background to rank reads by proximity, and a keeper that is down
    /// keeps its URL place after the reachable ones. Call it within a Tokio
    /// runtime.
    pub fn open(
        journal_url: &str,
        credentials: &Credentials,
        deadline: Duration,
    ) -> io::Result<(Self, Vec<KeeperId>)> {
        let entries = parse_journal_url(journal_url)?;
        let keepers: Vec<KeeperId> = entries.iter().map(|(id, _)| *id).collect();
        let transport = Self::new(
            credentials,
            entries
                .into_iter()
                .map(|(id, address)| (id, address.to_owned())),
            deadline,
        )?;
        for route in transport.routes.values() {
            tokio::spawn(probe(
                route.clone(),
                transport.tls.clone(),
                transport.proximity.clone(),
                deadline,
            ));
        }
        Ok((transport, keepers))
    }

    async fn exchange(&self, keeper: KeeperId, request: Request) -> Result<Reply, TransportError> {
        let route = self
            .routes
            .get(&keeper)
            .ok_or(TransportError::Unreachable)?;
        // Takeover and background frames stay off the ordered commit connection.
        let class = Traffic::of(&request);
        let measured = if class == Traffic::Background
            || matches!(
                request,
                Request::StageOriginal { .. }
                    | Request::SampleClock { .. }
                    | Request::Recover { .. }
                    | Request::FinishPublication { .. }
                    | Request::Envelope(_)
            ) {
            None
        } else {
            let measured = MeasuredRequest::new(&request);
            if measured.enveloped_len() < SHARED_REQUEST_BYTES {
                drop(request);
                let mux = if class == Traffic::Commit { &route.shared } else { &route.takeover_shared };
                return mux.call(measured).await;
            }
            Some(measured)
        };
        let _lane = match class {
            Traffic::Commit => None,
            Traffic::Takeover => Some(route.takeover.acquire().await.expect("open route")),
            Traffic::Background => Some(route.background.acquire().await.expect("open route")),
        };
        let _connection = route.connections.acquire().await.expect("open route");
        let request = match measured {
            Some(measured) => {
                drop(request);
                RequestWrite::single(measured)
            }
            None => RequestWrite::preflight(request),
        }
        .map_err(protocol)?;
        let idle = route.idle.lock().channels.pop().map(|(_, channel)| channel);
        let mut channel = match idle {
            Some(channel) => channel,
            None => {
                let (peer, channel) = connect(&self.tls, &route.address)
                    .await
                    .map_err(connection_error)?;
                if peer != keeper {
                    return Err(TransportError::Protocol(
                        "keeper URI does not match route".into(),
                    ));
                }
                channel
            }
        };
        request
            .write(&mut channel)
            .await
            .map_err(connection_error)?;
        let reply = decode_reply(read_frame(&mut channel).await.map_err(connection_error)?)
            .map_err(protocol)?;
        route.recycle(channel);
        Ok(reply)
    }
}

impl Transport for TcpTransport {
    fn identity(&self) -> &Identity {
        &self.identity
    }

    fn read_order(&self, mut ensemble: [KeeperId; 3]) -> [KeeperId; 3] {
        let proximity = self.proximity.lock();
        ensemble.sort_by_key(|keeper| {
            proximity
                .order
                .iter()
                .position(|id| id == keeper)
                .unwrap_or(usize::MAX)
        });
        ensemble
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        let wait = match request {
            Request::Read { wait_ms, .. } => Duration::from_millis(u64::from(wait_ms)),
            _ => Duration::ZERO,
        };
        Box::pin(async move {
            timeout(
                self.deadline.saturating_add(wait),
                self.exchange(keeper, request),
            )
            .await
            .map_err(|_| TransportError::TimedOut)?
        })
    }
}

/// Connect to `route` once, rank it by when that completed, and keep the
/// connection for its first calls.
async fn probe(
    route: Arc<Route>,
    tls: TlsConnector,
    proximity: Arc<Mutex<Proximity>>,
    deadline: Duration,
) {
    let Ok(Ok((peer, channel))) = timeout(deadline, connect(&tls, &route.address)).await else {
        return;
    };
    if peer != route.keeper {
        return;
    }
    route.shared.adopt(channel);
    let mut proximity = proximity.lock();
    let Proximity { order, measured } = &mut *proximity;
    if let Some(position) = order.iter().position(|id| *id == route.keeper) {
        let keeper = order.remove(position);
        order.insert(*measured, keeper);
        *measured += 1;
    }
}

async fn connect(tls: &TlsConnector, address: &str) -> io::Result<(KeeperId, Channel)> {
    let socket = TcpStream::connect(address).await?;
    socket.set_nodelay(true)?;
    // The server verifier validates a keeper URI identity. SNI and DNS names are unused.
    let name = ServerName::try_from("logkeeper").expect("valid placeholder name");
    let channel = tls.connect(name, socket).await?;
    let (_, peer) = channel.get_ref();
    if peer.alpn_protocol() != Some(ALPN) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "invalid keeper ALPN",
        ));
    }
    let id = keeper_id(leaf(peer.peer_certificates())?)?;
    Ok((id, channel))
}

impl Credentials {
    /// The credentials in `dir`: `certificate.pem`, `private-key.pem` and
    /// `ca.pem`, as `deploy/issue-client.sh` and `logkeeper dev` write them.
    pub fn from_directory(dir: &Path) -> Self {
        Self {
            certificate: dir.join("certificate.pem"),
            private_key: dir.join("private-key.pem"),
            ca: dir.join("ca.pem"),
        }
    }

    fn server(&self, keeper: KeeperId) -> io::Result<(TlsAcceptor, Vec<u8>)> {
        Self::build_server(
            keeper,
            certificates(&self.certificate)?,
            self.key()?,
            self.root_store()?,
        )
    }

    fn build_server(
        keeper: KeeperId,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
        roots: RootCertStore,
    ) -> io::Result<(TlsAcceptor, Vec<u8>)> {
        let provider = Arc::new(ring::default_provider());
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
                .build()
                .map_err(display_error)?;
        let certificate = leaf(Some(&chain))?;
        if keeper_id(certificate)? != keeper {
            return Err(invalid("configured keeper does not match certificate URI"));
        }
        let (_, certificate) =
            parse_x509_certificate(certificate.as_ref()).map_err(display_error)?;
        let public_key = certificate.public_key().subject_public_key.data.to_vec();
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])
            .map_err(display_error)?
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain, key)
            .map_err(display_error)?;
        config.alpn_protocols = vec![ALPN.to_vec()];
        config.send_tls13_tickets = 0;
        Ok((TlsAcceptor::from(Arc::new(config)), public_key))
    }

    fn client(&self) -> io::Result<(TlsConnector, Identity)> {
        let chain = certificates(&self.certificate)?;
        let identity = client_identity(leaf(Some(&chain))?)?;
        Ok((self.connector(chain)?, identity))
    }

    fn connector(&self, chain: Vec<CertificateDer<'static>>) -> io::Result<TlsConnector> {
        Self::build_connector(chain, self.key()?, self.root_store()?)
    }

    fn build_connector(
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
        roots: RootCertStore,
    ) -> io::Result<TlsConnector> {
        let provider = Arc::new(ring::default_provider());
        let verifier = Arc::new(KeeperVerifier {
            roots,
            algorithms: provider.signature_verification_algorithms,
        });
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])
            .map_err(display_error)?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(chain, key)
            .map_err(display_error)?;
        config.alpn_protocols = vec![ALPN.to_vec()];
        config.enable_sni = false;
        config.resumption = rustls::client::Resumption::disabled();
        Ok(TlsConnector::from(Arc::new(config)))
    }

    pub(super) fn key(&self) -> io::Result<PrivateKeyDer<'static>> {
        PrivateKeyDer::from_pem_file(&self.private_key).map_err(display_error)
    }

    pub(super) fn root_store(&self) -> io::Result<RootCertStore> {
        let mut roots = RootCertStore::empty();
        for certificate in certificates(&self.ca)? {
            roots.add(certificate).map_err(display_error)?;
        }
        Ok(roots)
    }
}

#[derive(Debug)]
struct KeeperVerifier {
    roots: RootCertStore,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for KeeperVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let certificate = ParsedCertificate::try_from(end_entity)?;
        verify_server_cert_signed_by_trust_anchor(
            &certificate,
            &self.roots,
            intermediates,
            now,
            self.algorithms.all,
        )?;
        keeper_id(end_entity).map_err(|_| CertificateError::NotValidForName)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

fn certificates(path: &Path) -> io::Result<Vec<CertificateDer<'static>>> {
    CertificateDer::pem_file_iter(path)
        .map_err(display_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(display_error)
}

pub(super) fn leaf<'cert, 'der>(
    chain: Option<&'cert [CertificateDer<'der>]>,
) -> io::Result<&'cert CertificateDer<'der>> {
    chain
        .and_then(|chain| chain.first())
        .ok_or_else(|| invalid("missing peer certificate"))
}

pub(super) fn valid_client_uri(uri: &str) -> bool {
    uri.strip_prefix(CLIENT_URI)
        .is_some_and(|name| !name.is_empty() && uri.len() <= 4096)
}

fn certificate_uri(certificate: &CertificateDer<'_>, prefix: &str) -> io::Result<String> {
    let (remaining, certificate) =
        parse_x509_certificate(certificate.as_ref()).map_err(display_error)?;
    if !remaining.is_empty() {
        return Err(invalid("trailing certificate bytes"));
    }
    let san = certificate
        .subject_alternative_name()
        .map_err(display_error)?
        .ok_or_else(|| invalid("missing certificate URI SAN"))?;
    let mut names = san.value.general_names.iter().filter_map(|san| match san {
        GeneralName::URI(uri) if uri.starts_with(prefix) => Some(*uri),
        _ => None,
    });
    let uri = names
        .next()
        .ok_or_else(|| invalid("missing Logkeeper certificate URI"))?;
    if names.next().is_some() || uri.len() <= prefix.len() {
        return Err(invalid("ambiguous or empty Logkeeper certificate URI"));
    }
    Ok(uri.to_owned())
}

pub(super) fn client_identity(certificate: &CertificateDer<'_>) -> io::Result<Identity> {
    let uri = certificate_uri(certificate, CLIENT_URI)?;
    if !valid_client_uri(&uri) {
        return Err(invalid("invalid client URI"));
    }
    Ok(Identity::from(uri))
}

pub(super) fn keeper_id(certificate: &CertificateDer<'_>) -> io::Result<KeeperId> {
    let uri = certificate_uri(certificate, KEEPER_URI)?;
    let id = uuid::Uuid::parse_str(&uri[KEEPER_URI.len()..]).map_err(display_error)?;
    if id.is_nil() || id.to_string() != uri[KEEPER_URI.len()..] {
        return Err(invalid("keeper URI requires a nonzero canonical UUID"));
    }
    Ok(KeeperId(id.as_u128()))
}

/// Most keepers a journal URL can list.
const MAX_URL_KEEPERS: usize = 1024;

/// Parse `logkeeper+tls://UUID@HOST:PORT,UUID@HOST:PORT,UUID@HOST:PORT[,...]`:
/// every keeper by name, spares included, each once.
fn parse_journal_url(url: &str) -> io::Result<Vec<(KeeperId, &str)>> {
    let entries = url
        .strip_prefix("logkeeper+tls://")
        .ok_or_else(|| invalid("invalid journal URL scheme"))?
        .split(',')
        .map(|entry| {
            let (id, address) = entry
                .split_once('@')
                .ok_or_else(|| invalid("a journal URL entry needs a keeper UUID"))?;
            let id = uuid::Uuid::parse_str(id)
                .map_err(|_| invalid("invalid journal URL keeper UUID"))?
                .as_u128();
            if id == 0 {
                return Err(invalid("invalid journal URL keeper UUID"));
            }
            if address.is_empty() || address.contains(['/', '?', '#', '@']) {
                return Err(invalid("invalid journal URL keeper address"));
            }
            Ok((KeeperId(id), address))
        })
        .collect::<io::Result<Vec<_>>>()?;
    if !(3..=MAX_URL_KEEPERS).contains(&entries.len()) {
        return Err(invalid("expected at least three keepers"));
    }
    if entries
        .iter()
        .enumerate()
        .any(|(i, (id, _))| entries[..i].iter().any(|(seen, _)| seen == id))
    {
        return Err(invalid("duplicate journal URL keeper"));
    }
    Ok(entries)
}

/// The named entries of a journal URL whose entries may omit the keeper
/// UUID (`logkeeper+tls://HOST:PORT,...`), as `journal init` takes it before
/// the keepers' IDs are known. Each keeper's ID comes from its mutually
/// authenticated TLS certificate, and a named entry must match it. Returns
/// the entries in URL order.
pub async fn discover(
    journal_url: &str,
    credentials: &Credentials,
    deadline: Duration,
) -> io::Result<Vec<(KeeperId, String)>> {
    let addresses = journal_url
        .strip_prefix("logkeeper+tls://")
        .ok_or_else(|| invalid("invalid journal URL scheme"))?
        .split(',')
        .map(|entry| match entry.split_once('@') {
            Some((id, address)) => {
                let id = uuid::Uuid::parse_str(id)
                    .map_err(|_| invalid("invalid journal URL keeper UUID"))?;
                Ok((Some(KeeperId(id.as_u128())), address))
            }
            None => Ok((None, entry)),
        })
        .collect::<io::Result<Vec<_>>>()?;
    if addresses
        .iter()
        .any(|(_, address)| address.is_empty() || address.contains(['/', '?', '#', '@']))
    {
        return Err(invalid("invalid journal URL keeper address"));
    }
    let (tls, _) = credentials.client()?;
    let mut entries = Vec::with_capacity(addresses.len());
    for (named, address) in addresses {
        let (id, _) = timeout(deadline, connect(&tls, address))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "keeper did not answer"))??;
        if named.is_some_and(|named| named != id) {
            return Err(invalid("a journal URL entry names another keeper"));
        }
        entries.push((id, address.to_owned()));
    }
    let url = named_url(&entries);
    parse_journal_url(&url)?;
    Ok(entries)
}

/// The journal URL naming every entry: `logkeeper+tls://UUID@HOST:PORT,...`.
pub fn named_url(entries: &[(KeeperId, String)]) -> String {
    let entries: Vec<String> = entries
        .iter()
        .map(|(id, address)| format!("{}@{address}", uuid::Uuid::from_u128(id.0)))
        .collect();
    format!("logkeeper+tls://{}", entries.join(","))
}

/// The named entries of `journal_url`, in URL order.
pub fn journal_url_entries(journal_url: &str) -> io::Result<Vec<(KeeperId, String)>> {
    Ok(parse_journal_url(journal_url)?
        .into_iter()
        .map(|(id, address)| (id, address.to_owned()))
        .collect())
}

fn display_error(error: impl std::fmt::Display) -> io::Error {
    invalid(&error.to_string())
}
fn protocol(error: io::Error) -> TransportError {
    TransportError::Protocol(error.to_string())
}
fn connection_error(error: io::Error) -> TransportError {
    match error.kind() {
        io::ErrorKind::InvalidData | io::ErrorKind::PermissionDenied => protocol(error),
        io::ErrorKind::TimedOut => TransportError::TimedOut,
        _ => TransportError::Unreachable,
    }
}

#[cfg(test)]
pub(super) mod tests;
