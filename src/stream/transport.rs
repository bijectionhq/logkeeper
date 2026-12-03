//! The kernel wire over mutually authenticated TLS (ALPN `logkeeper/kernel/2`).
//!
//! Every node (database node, steward, repairer, keeper) holds one
//! certificate whose URI SANs name it (IMPLEMENTATION §2.5):
//!
//! - `urn:logkeeper:node:<uuid>`
//! - `urn:logkeeper:cell:<cell>` and `urn:logkeeper:pool:<pool>`
//! - `urn:logkeeper:role:<node|steward|repairer|keeper>`
//! - optionally, and for `steward` only, `urn:logkeeper:journal:<032x>`
//!
//! A `steward` is the cell's reconciler (OD-SP11): it may claim `Custody`
//! tenures on segments whose genesis names its cell. A steward whose
//! certificate names a journal also writes that journal's own log, raises
//! its keepers' create floors and requests forgetting.
//!
//! The keeper derives the request's [`Caller`] from the authenticated peer
//! certificate alone (`caller`); no message carries an identity as proof.
//! `Caller.key` is the SHA-256 of the certificate's SubjectPublicKeyInfo,
//! which is also every ballot's identity (`Transport::identity_id`), and
//! `Caller.node` is the certificate's node UUID, which every ballot must
//! carry (`Ballot::node`) and keepers report as `holder_node`.
//!
//! Clients reach keepers through a [`Discovery`] (`<uuid>.<domain>:5448` in
//! DNS deployments) and check that the answering certificate names the
//! keeper they asked for with the `keeper` role.

use std::{
    collections::HashMap,
    fmt, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use futures::{StreamExt, stream::FuturesOrdered};
use journal_contract::BoxFuture;
use journal_history::{
    KeeperId, Lsn,
    attest::{RosterEntry, stamp::Stamp},
    kernel::{
        Caller, CellId, IdentityId, JournalId, KeyDigest, Member, NodeId, PoolId, Role, Scope,
    },
};
use parking_lot::{Mutex, RwLock};
use sha2::{Digest as _, Sha256};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinSet,
    time::timeout,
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
    archive::{Archive, ArchiveConfig},
    keeper::{
        ArchiveDriver, HistoryKeys, KernelKeeper, KernelKeeperConfig, Outputs,
        metrics,
    },
    kwire::{
        ALPN, KReply, KRequest, Reply, Request, Transport, TransportError,
        codec::{read_reply, read_request, write_reply, write_request},
    },
};

pub use super::keeper::durability::SyncMode;

/// The port every keeper serves the kernel wire on.
pub const KEEPER_PORT: u16 = 5448;
/// The trust anchors when `NodeIdentity::load` is given no CA: this
/// variable, else `ca.pem` beside the certificate.
pub const CA_ENV: &str = "LOGKEEPER_CA";
/// A DNS discovery domain: keeper `<uuid>` is at `<uuid>.<domain>:5448`.
pub const DISCOVERY_ENV: &str = "LOGKEEPER_DISCOVERY";
/// A static keeper list, `<uuid>@<host:port>,...`; it wins over DNS.
pub const KEEPERS_ENV: &str = "LOGKEEPER_KEEPERS";

const URN: &str = "urn:logkeeper:";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const FRAME_TIMEOUT: Duration = Duration::from_secs(60);
const IDLE_PER_KEEPER: usize = 8;
/// Connections one keeper serves at once.
const CONNECTIONS: usize = 4096;
/// Requests one connection decides concurrently, answered in order.
const SERVER_PIPELINE: usize = 64;
const MAX_URI_BYTES: usize = 4096;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn display_error(error: impl fmt::Display) -> io::Error {
    invalid(error.to_string())
}

// ---------------------------------------------------------------------------
// Certificates and callers
// ---------------------------------------------------------------------------

/// Why a peer certificate yields no [`Caller`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallerError {
    /// The certificate does not parse as X.509, or has trailing bytes.
    Malformed,
    /// A required Logkeeper URI SAN is absent.
    Missing(&'static str),
    /// A Logkeeper URI SAN appears more than once.
    Duplicate(&'static str),
    /// A Logkeeper URI SAN has an invalid value, or an unknown kind.
    Invalid(&'static str),
    /// A `journal` SAN on a non-pool certificate, or none on a pool one.
    Journal,
}

impl fmt::Display for CallerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => formatter.write_str("malformed peer certificate"),
            Self::Missing(kind) => write!(formatter, "missing urn:logkeeper:{kind} SAN"),
            Self::Duplicate(kind) => write!(formatter, "duplicate urn:logkeeper:{kind} SAN"),
            Self::Invalid(kind) => write!(formatter, "invalid urn:logkeeper:{kind} SAN"),
            Self::Journal => formatter.write_str("a journal SAN belongs to steward certificates only"),
        }
    }
}

impl std::error::Error for CallerError {}

impl From<CallerError> for io::Error {
    fn from(error: CallerError) -> Self {
        io::Error::new(io::ErrorKind::PermissionDenied, error)
    }
}

/// Everything a Logkeeper certificate names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Named {
    pub node: KeeperId,
    pub caller: Caller,
}

/// The [`Caller`] of an authenticated peer certificate (§2.5).
pub fn caller(peer: &CertificateDer<'_>) -> Result<Caller, CallerError> {
    named(peer).map(|named| named.caller)
}

/// The node UUID and the [`Caller`] of a certificate.
pub fn named(peer: &CertificateDer<'_>) -> Result<Named, CallerError> {
    let (remaining, certificate) =
        parse_x509_certificate(peer.as_ref()).map_err(|_| CallerError::Malformed)?;
    if !remaining.is_empty() {
        return Err(CallerError::Malformed);
    }
    let key: KeyDigest = Sha256::digest(certificate.tbs_certificate.subject_pki.raw).into();
    let san = certificate
        .subject_alternative_name()
        .map_err(|_| CallerError::Malformed)?
        .ok_or(CallerError::Missing("node"))?;
    let mut node = None;
    let mut cell = None;
    let mut pool = None;
    let mut role = None;
    let mut journal = None;
    for name in &san.value.general_names {
        let GeneralName::URI(uri) = name else {
            continue;
        };
        let Some(rest) = uri.strip_prefix(URN) else {
            continue;
        };
        if uri.len() > MAX_URI_BYTES {
            return Err(CallerError::Invalid("uri"));
        }
        let (kind, value) = rest.split_once(':').ok_or(CallerError::Invalid("uri"))?;
        match kind {
            "node" => set(&mut node, "node", parse_node(value)?)?,
            "cell" => set(
                &mut cell,
                "cell",
                CellId::new(value).ok_or(CallerError::Invalid("cell"))?,
            )?,
            "pool" => set(
                &mut pool,
                "pool",
                PoolId::new(value).ok_or(CallerError::Invalid("pool"))?,
            )?,
            "role" => set(&mut role, "role", parse_role(value)?)?,
            "journal" => set(&mut journal, "journal", parse_journal(value)?)?,
            _ => return Err(CallerError::Invalid("kind")),
        }
    }
    let node = node.ok_or(CallerError::Missing("node"))?;
    let role = role.ok_or(CallerError::Missing("role"))?;
    let scope = Scope {
        cell: cell.ok_or(CallerError::Missing("cell"))?,
        pool: pool.ok_or(CallerError::Missing("pool"))?,
    };
    if journal.is_some() && !matches!(role, Role::Steward) {
        return Err(CallerError::Journal);
    }
    Ok(Named {
        node,
        caller: Caller {
            key,
            role,
            scope,
            journal,
            node: NodeId(node.0),
        },
    })
}

fn set<T>(slot: &mut Option<T>, kind: &'static str, value: T) -> Result<(), CallerError> {
    if slot.replace(value).is_some() {
        return Err(CallerError::Duplicate(kind));
    }
    Ok(())
}

fn parse_node(value: &str) -> Result<KeeperId, CallerError> {
    let id = uuid::Uuid::parse_str(value).map_err(|_| CallerError::Invalid("node"))?;
    if id.is_nil() || id.to_string() != value {
        return Err(CallerError::Invalid("node"));
    }
    Ok(KeeperId(id.as_u128()))
}

fn parse_role(value: &str) -> Result<Role, CallerError> {
    match value {
        "node" => Ok(Role::Node),
        "steward" => Ok(Role::Steward),
        "repairer" => Ok(Role::Repairer),
        "keeper" => Ok(Role::Keeper),
        _ => Err(CallerError::Invalid("role")),
    }
}

fn parse_journal(value: &str) -> Result<JournalId, CallerError> {
    if value.len() != 32 || !value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(CallerError::Invalid("journal"));
    }
    u128::from_str_radix(value, 16)
        .map(JournalId)
        .map_err(|_| CallerError::Invalid("journal"))
}

/// This node's certificate chain, private key and trust anchors.
pub struct NodeIdentity {
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    roots: Arc<RootCertStore>,
    named: Named,
}

impl Clone for NodeIdentity {
    fn clone(&self) -> Self {
        Self {
            chain: self.chain.clone(),
            key: self.key.clone_key(),
            roots: Arc::clone(&self.roots),
            named: self.named.clone(),
        }
    }
}

impl fmt::Debug for NodeIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NodeIdentity")
            .field("named", &self.named)
            .finish_non_exhaustive()
    }
}

impl NodeIdentity {
    /// Load a PEM certificate chain and private key. The trust anchors are
    /// `$LOGKEEPER_CA`, else `ca.pem` beside the certificate.
    pub fn load(cert: &Path, key: &Path) -> io::Result<Self> {
        let ca = match std::env::var_os(CA_ENV) {
            Some(path) => PathBuf::from(path),
            None => cert
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("ca.pem"),
        };
        Self::load_with_ca(cert, key, &ca)
    }

    pub fn load_with_ca(cert: &Path, key: &Path, ca: &Path) -> io::Result<Self> {
        let chain = certificates(cert)?;
        let key = PrivateKeyDer::from_pem_file(key).map_err(display_error)?;
        let mut roots = RootCertStore::empty();
        for certificate in certificates(ca)? {
            roots.add(certificate).map_err(display_error)?;
        }
        Self::new(chain, key, roots)
    }

    pub fn new(
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
        roots: RootCertStore,
    ) -> io::Result<Self> {
        let leaf = chain
            .first()
            .ok_or_else(|| invalid("empty certificate chain"))?;
        let named = named(leaf)?;
        Ok(Self {
            chain,
            key,
            roots: Arc::new(roots),
            named,
        })
    }

    /// SHA-256 of this node's SubjectPublicKeyInfo: every ballot's identity.
    pub fn key_digest(&self) -> KeyDigest {
        self.named.caller.key
    }

    /// The node UUID the certificate names.
    pub fn node(&self) -> KeeperId {
        self.named.node
    }

    /// How a keeper sees this node.
    pub fn caller(&self) -> &Caller {
        &self.named.caller
    }

    /// The SubjectPublicKeyInfo key bytes, which history keys must differ from.
    pub fn public_key(&self) -> io::Result<Vec<u8>> {
        let (_, certificate) =
            parse_x509_certificate(self.chain[0].as_ref()).map_err(display_error)?;
        Ok(certificate.public_key().subject_public_key.data.to_vec())
    }

    fn provider() -> Arc<rustls::crypto::CryptoProvider> {
        Arc::new(ring::default_provider())
    }

    fn connector(&self) -> io::Result<TlsConnector> {
        let provider = Self::provider();
        let verifier = Arc::new(KeeperVerifier {
            roots: Arc::clone(&self.roots),
            algorithms: provider.signature_verification_algorithms,
        });
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])
            .map_err(display_error)?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(self.chain.clone(), self.key.clone_key())
            .map_err(display_error)?;
        config.alpn_protocols = vec![ALPN.to_vec()];
        config.enable_sni = false;
        config.resumption = rustls::client::Resumption::disabled();
        Ok(TlsConnector::from(Arc::new(config)))
    }

    fn acceptor(&self) -> io::Result<TlsAcceptor> {
        if !matches!(self.named.caller.role, Role::Keeper) {
            return Err(invalid("a keeper serves with a keeper-role certificate"));
        }
        let provider = Self::provider();
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::clone(&self.roots), Arc::clone(&provider))
                .build()
                .map_err(display_error)?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])
            .map_err(display_error)?
            .with_client_cert_verifier(verifier)
            .with_single_cert(self.chain.clone(), self.key.clone_key())
            .map_err(display_error)?;
        config.alpn_protocols = vec![ALPN.to_vec()];
        config.send_tls13_tickets = 0;
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}

/// A keeper's server certificate must chain to the trust anchors and carry
/// the `keeper` role. Which keeper it names is checked after the handshake
/// against the keeper the client dialed.
#[derive(Debug)]
struct KeeperVerifier {
    roots: Arc<RootCertStore>,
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
        match named(end_entity) {
            Ok(named) if matches!(named.caller.role, Role::Keeper) => {
                Ok(ServerCertVerified::assertion())
            }
            _ => Err(CertificateError::NotValidForName.into()),
        }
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

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// Where a keeper listens. Discovery is not trusted: the answering
/// certificate must name the keeper asked for.
pub trait Discovery: Send + Sync {
    /// A `host:port` for `keeper`.
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<String>>;
}

/// `<uuid>.<domain>:5448`.
#[derive(Clone, Debug)]
pub struct DnsDiscovery {
    domain: String,
}

impl DnsDiscovery {
    pub fn new(domain: String) -> Self {
        Self {
            domain: domain.trim_end_matches('.').to_owned(),
        }
    }
}

impl Discovery for DnsDiscovery {
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<String>> {
        let name = format!(
            "{}.{}:{KEEPER_PORT}",
            uuid::Uuid::from_u128(keeper.0),
            self.domain
        );
        Box::pin(async move { Ok(name) })
    }
}

/// A fixed keeper list, for tests and small deployments.
#[derive(Clone, Debug, Default)]
pub struct StaticDiscovery {
    keepers: HashMap<KeeperId, String>,
}

impl StaticDiscovery {
    pub fn new(keepers: impl IntoIterator<Item = (KeeperId, String)>) -> Self {
        Self {
            keepers: keepers.into_iter().collect(),
        }
    }

    /// Parse `<uuid>@<host:port>,...`.
    pub fn parse(list: &str) -> io::Result<Self> {
        let mut keepers = HashMap::new();
        for entry in list.split(',').filter(|entry| !entry.is_empty()) {
            let (id, address) = entry
                .split_once('@')
                .ok_or_else(|| invalid("keeper entries are <uuid>@<host:port>"))?;
            let id = parse_node(id).map_err(io::Error::from)?;
            if address.is_empty() || keepers.insert(id, address.to_owned()).is_some() {
                return Err(invalid("empty or duplicate keeper entry"));
            }
        }
        Ok(Self { keepers })
    }
}

impl Discovery for StaticDiscovery {
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<String>> {
        let address = self.keepers.get(&keeper).cloned().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "keeper not in the static list")
        });
        Box::pin(async move { address })
    }
}

/// The deployment's discovery: `$LOGKEEPER_KEEPERS`, else
/// `$LOGKEEPER_DISCOVERY` as a DNS domain.
pub fn environment_discovery() -> io::Result<Arc<dyn Discovery>> {
    if let Ok(list) = std::env::var(KEEPERS_ENV) {
        return Ok(Arc::new(StaticDiscovery::parse(&list)?));
    }
    match std::env::var(DISCOVERY_ENV) {
        Ok(domain) if !domain.is_empty() => Ok(Arc::new(DnsDiscovery::new(domain))),
        _ => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "set LOGKEEPER_KEEPERS or LOGKEEPER_DISCOVERY",
        )),
    }
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

type Channel = TlsStream<TcpStream>;

/// Kernel-wire calls from this node to any keeper. The certificate chain
/// is swappable in place (`Transport::renew`, SPEC P6).
pub fn connect(identity: NodeIdentity, discovery: Arc<dyn Discovery>) -> Arc<dyn Transport> {
    Arc::new(Client {
        tls: RwLock::new(ClientTls {
            connector: identity.connector().map_err(|error| error.to_string()),
            generation: 0,
        }),
        caller: identity.caller().clone(),
        discovery,
        idle: Mutex::new(HashMap::new()),
    })
}

/// The chain new connections present, and which renewal it came from.
struct ClientTls {
    /// A broken local certificate fails every call, not construction.
    connector: Result<TlsConnector, String>,
    /// Bumped by every renewal. A channel opened under an older
    /// generation finishes its call and is then closed, never pooled.
    generation: u64,
}

struct Client {
    tls: RwLock<ClientTls>,
    /// What every keeper derives from this node's certificate. Fixed for
    /// the process: `key` is every ballot's identity and `node` every
    /// ballot's node, so a renewal must name the same caller.
    caller: Caller,
    discovery: Arc<dyn Discovery>,
    idle: Mutex<HashMap<KeeperId, Vec<(u64, Channel)>>>,
}

impl Client {
    async fn open(&self, keeper: KeeperId) -> Result<(u64, Channel), TransportError> {
        let (connector, generation) = {
            let tls = self.tls.read();
            let connector = tls
                .connector
                .clone()
                .map_err(TransportError::Protocol)?;
            (connector, tls.generation)
        };
        let address = self
            .discovery
            .locate(keeper)
            .await
            .map_err(|_| TransportError::Unreachable)?;
        let channel = timeout(CONNECT_TIMEOUT, async {
            let socket = TcpStream::connect(address).await?;
            socket.set_nodelay(true)?;
            // The verifier checks the keeper's URI identity; SNI is unused.
            let name = ServerName::try_from("logkeeper").expect("valid placeholder name");
            connector.connect(name, socket).await
        })
        .await
        .map_err(|_| TransportError::TimedOut)?
        .map_err(|_| TransportError::Unreachable)?;
        let (_, session) = channel.get_ref();
        if session.alpn_protocol() != Some(ALPN) {
            return Err(TransportError::Protocol("keeper ALPN mismatch".into()));
        }
        let answered = session
            .peer_certificates()
            .and_then(|chain| chain.first())
            .and_then(|leaf| named(leaf).ok());
        match answered {
            Some(named) if named.node == keeper && matches!(named.caller.role, Role::Keeper) => {
                Ok((generation, channel))
            }
            _ => Err(TransportError::Protocol(
                "the answering certificate names another keeper".into(),
            )),
        }
    }

    fn generation(&self) -> u64 {
        self.tls.read().generation
    }

    /// A pooled channel opened under the current chain. Channels of an
    /// older chain are dropped here, which closes them.
    fn take_idle(&self, keeper: KeeperId) -> Option<(u64, Channel)> {
        let current = self.generation();
        let mut idle = self.idle.lock();
        let channels = idle.get_mut(&keeper)?;
        while let Some((generation, channel)) = channels.pop() {
            if generation == current {
                return Some((generation, channel));
            }
        }
        None
    }

    /// Pools a channel after its call, unless a renewal superseded the
    /// chain it was opened with: that channel has drained and closes.
    fn put_idle(&self, keeper: KeeperId, generation: u64, channel: Channel) {
        if generation != self.generation() {
            return;
        }
        let mut idle = self.idle.lock();
        let channels = idle.entry(keeper).or_default();
        if channels.len() < IDLE_PER_KEEPER {
            channels.push((generation, channel));
        }
    }

    /// SPEC P6: install a renewed chain over the same key. Calls in flight
    /// finish on their connections, which then close; every connection
    /// opened afterwards presents the new chain. Ballots, tenures and
    /// sessions are untouched, because the caller keepers derive (key
    /// digest, node, role, scope) is the same.
    fn renew_identity(&self, identity: NodeIdentity) -> io::Result<()> {
        let renewed = identity.caller();
        if renewed.key != self.caller.key {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a renewal keeps the key: the key digest is every ballot's identity",
            ));
        }
        if *renewed != self.caller {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a renewal names the same node, cell, pool, role and journal",
            ));
        }
        // Build before swapping: a bad chain leaves the current one in use.
        let connector = identity.connector()?;
        {
            let mut tls = self.tls.write();
            tls.connector = Ok(connector);
            tls.generation = tls.generation.wrapping_add(1);
        }
        // Idle channels of the old chain close now.
        self.idle.lock().clear();
        Ok(())
    }

    async fn exchange(channel: &mut Channel, request: &Request) -> io::Result<Reply> {
        write_request(channel, request).await?;
        read_reply(channel).await
    }
}

impl Transport for Client {
    fn identity_id(&self) -> IdentityId {
        self.caller.key
    }

    fn node_id(&self) -> NodeId {
        self.caller.node
    }

    fn renew(&self, identity: NodeIdentity) -> io::Result<()> {
        self.renew_identity(identity)
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            // A pooled connection may have been closed by the keeper; retry
            // once on a fresh one. Kernel requests are safe to repeat.
            if let Some((generation, mut channel)) = self.take_idle(keeper)
                && let Ok(Ok(reply)) =
                    timeout(CALL_TIMEOUT, Self::exchange(&mut channel, &request)).await
                {
                    self.put_idle(keeper, generation, channel);
                    return Ok(reply);
                }
            let (generation, mut channel) = self.open(keeper).await?;
            match timeout(CALL_TIMEOUT, Self::exchange(&mut channel, &request)).await {
                Err(_) => Err(TransportError::TimedOut),
                Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
                    Err(TransportError::Protocol(error.to_string()))
                }
                Ok(Err(_)) => Err(TransportError::Unreachable),
                Ok(Ok(reply)) => {
                    self.put_idle(keeper, generation, channel);
                    Ok(reply)
                }
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Keeper server
// ---------------------------------------------------------------------------

/// The `[archive]` section: this region's archive store comes from the
/// environment (lane C); the section paces the in-keeper driver.
#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveSection {
    /// The region's archive bucket. Absent: `LOGKEEPER_ARCHIVE_BUCKET`.
    #[serde(default)]
    pub bucket: Option<String>,
    #[serde(default)]
    pub period_secs: Option<u64>,
    #[serde(default)]
    pub follower_delay_ms: Option<u64>,
    /// `H_arch` in seconds. Refused below one hour, a sanity floor only.
    /// Absent: `archive::DEFAULT_HORIZON` (a week).
    #[serde(default)]
    pub horizon_secs: Option<u64>,
}

/// A keeper process's configuration.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Must match the certificate's `urn:logkeeper:node` UUID.
    pub keeper: uuid::Uuid,
    pub listen: SocketAddr,
    /// Prometheus text at `/metrics` over plain HTTP, normally loopback.
    #[serde(default)]
    pub metrics_listen: Option<SocketAddr>,
    /// The enrollment mount: `store_id` and the keeper's history keys.
    pub identity: PathBuf,
    /// The data mount: WAL, checkpoints and leaf ledgers.
    pub data: PathBuf,
    /// This keeper's failure domain, as enrolled in its journal's roster.
    pub zone: String,
    /// The journal whose roster enrolled this keeper (`032x`). Its pool
    /// manager may raise the create floor and request forgetting.
    pub journal: String,
    pub certificate: PathBuf,
    pub private_key: PathBuf,
    pub ca: PathBuf,
    /// Ed25519 PKCS#8 history keys, newest last.
    pub history_keys: Vec<PathBuf>,
    /// Free space below which only record-free requests are admitted.
    #[serde(default)]
    pub reserve_bytes: u64,
    #[serde(default)]
    pub sync_mode: SyncMode,
    /// Run the in-keeper archive driver against the environment's store.
    #[serde(default)]
    pub archive: Option<ArchiveSection>,
    /// `Q_cell`: the floor of every genesis's `q_W` this keeper admits. A
    /// cell constant; `Q_cell ≥ Λ/(1−ρ)` is a deploy gate.
    #[serde(default = "default_q_cell_ms")]
    pub q_cell_ms: u64,
    /// The stamp clock (L1-T).
    #[serde(default)]
    pub stamp: StampSection,
    /// Serve the segment wire (SPEC r4 §2) from `<data>/segments`.
    #[serde(default)]
    pub segments: Option<SegmentsSection>,
}

/// The `[segments]` section: the r4 segment store beside the kernel.
#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SegmentsSection {
    /// `q`: writer silence before a non-writer fence is admitted. A cell
    /// constant; writers use the same value (`LogConfig::quiet`).
    pub quiet_ms: u64,
    /// Most live segments held (`Full` beyond).
    #[serde(default = "SegmentsSection::default_capacity")]
    pub capacity: usize,
}

impl SegmentsSection {
    fn default_capacity() -> usize {
        1 << 20
    }
}

fn default_q_cell_ms() -> u64 {
    journal_history::kernel::Q_CELL_MS
}

/// The `[stamp]` section: how this keeper bounds its realtime clock when it
/// signs a challenge (`Stamp`, SPEC L1-T).
#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StampSection {
    /// Refuse to stamp when the clock's error bound exceeds this.
    #[serde(default = "StampSection::default_max_error_ms")]
    pub max_error_ms: u64,
    /// Added to the kernel's error estimate on both sides. Where the kernel
    /// keeps no estimate (not Linux), the whole bound.
    #[serde(default = "StampSection::default_margin_ms")]
    pub margin_ms: u64,
}

impl StampSection {
    fn default_max_error_ms() -> u64 {
        1_000
    }

    fn default_margin_ms() -> u64 {
        5
    }
}

impl Default for StampSection {
    fn default() -> Self {
        Self {
            max_error_ms: Self::default_max_error_ms(),
            margin_ms: Self::default_margin_ms(),
        }
    }
}

impl Config {
    pub fn read(path: &Path) -> io::Result<Self> {
        serde_json::from_slice(&std::fs::read(path)?).map_err(display_error)
    }

    fn journal(&self) -> io::Result<JournalId> {
        parse_journal(&self.journal).map_err(io::Error::from)
    }

    /// Open (or, on fresh mounts, enroll) the keeper and serve the kernel
    /// wire on `listener` until `stop`.
    pub async fn serve(self, listener: TcpListener, stop: CancellationToken) -> io::Result<()> {
        self.sync_mode.install();
        let identity =
            NodeIdentity::load_with_ca(&self.certificate, &self.private_key, &self.ca)?;
        let id = KeeperId(self.keeper.as_u128());
        if identity.node() != id || !matches!(identity.caller().role, Role::Keeper) {
            return Err(invalid("configured keeper does not match its certificate"));
        }
        let tls_key = identity.public_key()?;
        let keys = HistoryKeys::open(&self.history_keys, &tls_key)?;
        let outputs = Arc::new(NodeOutputs::new(id, &self.zone, keys, self.stamp)?);
        let key = outputs.enrollment.member.key;
        let config = KernelKeeperConfig {
            keeper: id,
            key,
            journal: self.journal()?,
            cell: identity.caller().scope.cell.clone(),
            reserve_bytes: self.reserve_bytes,
            q_cell_ms: self.q_cell_ms,
        };
        let enrolled = self.identity.join("store_id").try_exists()?;
        let (keeper, engine) = if enrolled {
            KernelKeeper::reopen(&self.identity, &self.data, config, outputs).await?
        } else {
            KernelKeeper::enroll(&self.identity, &self.data, config, outputs).await?
        };
        let acceptor = identity.acceptor()?;
        let segments = match self.segments {
            Some(section) => Some(Arc::new(crate::stream::log::store::SegmentStore::open(
                &self.data.join("segments"),
                journal_contract::next::log::KeeperId(id.0),
                &self.zone,
                section.quiet_ms,
                section.capacity,
            )?)),
            None => None,
        };

        let mut background = JoinSet::new();
        if let Some(address) = self.metrics_listen {
            let listener = TcpListener::bind(address).await?;
            let keeper = keeper.clone();
            let stop = stop.clone();
            background.spawn(async move {
                metrics::serve(listener, stop, move || {
                    let keeper = keeper.clone();
                    async move { render_metrics(&keeper).await }
                })
                .await;
                Ok(())
            });
        }
        // The archive store also decides first segments' roots (`Create`).
        let mut roots = None;
        if let Some(section) = &self.archive {
            let store = match &section.bucket {
                Some(bucket) => crate::stream::archive::bucket_store(bucket).await?,
                None => crate::stream::archive::environment_store()
                    .await?
                    .ok_or_else(|| invalid("an archive section needs an archive bucket"))?,
            };
            let mut archive_config = ArchiveConfig::default();
            if let Some(ms) = section.follower_delay_ms {
                archive_config.follower_delay = Duration::from_millis(ms);
            }
            if let Some(secs) = section.horizon_secs {
                // A sanity floor, not a retention guarantee: restore does not
                // read the archive (RTDB restores by an as-of fork), so
                // `H_arch` only has to outlast a slow collector pass, clock
                // skew and a lagging archive reader. An hour also catches a
                // value written in minutes or days by mistake.
                const MIN_HORIZON_SECS: u64 = 60 * 60;
                if secs < MIN_HORIZON_SECS {
                    return Err(invalid(format!(
                        "[archive] horizon_secs = {secs} is below the {MIN_HORIZON_SECS} s \
                         sanity floor"
                    )));
                }
                let horizon = Duration::from_secs(secs);
                archive_config.horizon = horizon;
            }
            let archive = Arc::new(Archive::keeper(store, id, archive_config));
            roots = Some(Roots {
                archive: Arc::clone(&archive),
                keeper: id,
            });
            let mut driver = ArchiveDriver::default();
            if let Some(secs) = section.period_secs {
                driver.period = Duration::from_secs(secs.max(1));
            }
            let peers = connect(identity.clone(), environment_discovery()?);
            let keeper = keeper.clone();
            let stop = stop.clone();
            background.spawn(async move { driver.run(keeper, archive, peers, stop).await });
        }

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
                accepted = listener.accept(), if connections.len() < CONNECTIONS => {
                    let Ok((socket, _)) = accepted else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let acceptor = acceptor.clone();
                    let keeper = keeper.clone();
                    let roots = roots.clone();
                    let segments = segments.clone();
                    connections.spawn(async move {
                        let _ = serve_connection(socket, acceptor, keeper, roots, segments).await;
                    });
                }
            }
        };
        connections.shutdown().await;
        background.shutdown().await;
        drop(keeper);
        let _ = engine.await;
        result
    }
}

/// This keeper's archive store, which writes the root of every log whose
/// first segment it is asked to join (IMPLEMENTATION §8.7).
#[derive(Clone)]
pub(crate) struct Roots {
    pub(crate) archive: Arc<Archive>,
    pub(crate) keeper: KeeperId,
}

/// One request: `Create` decides the root first, everything else goes to
/// the keeper as is.
pub(crate) async fn answer(
    keeper: &KernelKeeper,
    roots: Option<&Roots>,
    caller: Caller,
    request: Request,
) -> Result<Reply, TransportError> {
    let Request::Create {
        stream,
        genesis,
        supersedes,
    } = request
    else {
        return keeper.call(caller, request).await;
    };
    if let Some(roots) = roots {
        // Only an admitted creator, on a well-formed first segment that
        // names this keeper, gets a root written. The kernel re-checks all
        // of it, and the rest of `Join`'s admission, when it joins.
        let first = genesis.prev.is_none()
            && genesis.base == Lsn(0)
            && genesis.stream_id().ok() == Some(stream);
        if !first {
            return Ok(Reply::kernel(KReply::InvalidLink));
        }
        if !genesis.admits_create(&caller) {
            return Ok(Reply::kernel(KReply::Unauthorized));
        }
        if !genesis
            .members
            .iter()
            .any(|(member, _)| member.keeper == roots.keeper)
        {
            return Ok(Reply::kernel(KReply::NotMember));
        }
        match roots
            .archive
            .decide_root(genesis.log_id(), &genesis, supersedes)
            .await
        {
            Ok(root) if root == genesis => {}
            Ok(root) => return Ok(Reply::Rooted { genesis: root }),
            // Not definite: the creator retries, and nothing was joined.
            Err(_) => return Ok(Reply::kernel(KReply::Busy)),
        }
    }
    keeper
        .call(caller, Request::kernel(stream, KRequest::Join { genesis }))
        .await
}

/// One authenticated connection: derive the caller once, then decide its
/// requests concurrently (the keeper groups them into rounds) and answer
/// them in order.
async fn serve_connection(
    socket: TcpStream,
    acceptor: TlsAcceptor,
    keeper: KernelKeeper,
    roots: Option<Roots>,
    segments: Option<Arc<crate::stream::log::store::SegmentStore>>,
) -> io::Result<()> {
    socket.set_nodelay(true)?;
    let channel = timeout(FRAME_TIMEOUT, acceptor.accept(socket)).await??;
    let (_, session) = channel.get_ref();
    if session.alpn_protocol() != Some(ALPN) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "kernel wire requires ALPN logkeeper/kernel/2",
        ));
    }
    let leaf = session
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "no peer certificate"))?;
    let caller = caller(leaf)?;
    let (mut read, mut write) = tokio::io::split(channel);
    let (queue, mut requests) = mpsc::channel(SERVER_PIPELINE);
    let receive = async {
        loop {
            // An idle connection may stay open; a stalled frame may not.
            let request = read_request(&mut read).await?;
            if queue.send(request).await.is_err() {
                return Ok::<_, io::Error>(());
            }
        }
    };
    let send = async {
        let mut running = FuturesOrdered::new();
        let mut open = true;
        loop {
            tokio::select! {
                request = requests.recv(), if open && running.len() < SERVER_PIPELINE => match request {
                    Some(request) => {
                        let keeper = keeper.clone();
                        let roots = roots.clone();
                        let caller = caller.clone();
                        let segments = segments.clone();
                        running.push_back(async move {
                            match request {
                                Request::Segment { body } => {
                                    answer_segment(segments, &caller, body).await
                                }
                                request => answer(&keeper, roots.as_ref(), caller, request).await,
                            }
                        });
                    }
                    None => open = false,
                },
                Some(reply) = running.next(), if !running.is_empty() => {
                    let reply = reply.map_err(|error| io::Error::other(format!("{error:?}")))?;
                    timeout(FRAME_TIMEOUT, write_reply(&mut write, &reply)).await??;
                }
                else => return Ok::<_, io::Error>(()),
            }
        }
    };
    tokio::try_join!(receive, send)?;
    Ok(())
}

/// One segment-wire request: decided by the segment store, persisted, then
/// answered. Without a store, or on a malformed body, `Refused`. A failed
/// write answers nothing.
pub(crate) async fn answer_segment(
    segments: Option<Arc<crate::stream::log::store::SegmentStore>>,
    caller: &Caller,
    body: bytes::Bytes,
) -> Result<Reply, TransportError> {
    use crate::stream::log::{keeper, wire};
    let refused = |refusal| Reply::Segment {
        body: wire::encode_reply(&keeper::SegReply::Refused(refusal)).into(),
    };
    let Some(store) = segments else {
        return Ok(refused(keeper::SegRefusal::NotFound));
    };
    let Some(request) = wire::decode_request(&body) else {
        return Ok(refused(keeper::SegRefusal::Malformed));
    };
    let caller = keeper::Caller {
        key: caller.key,
        cell: caller.scope.cell.clone(),
        pool: caller.scope.pool.clone(),
    };
    match tokio::task::spawn_blocking(move || store.step(&caller, request)).await {
        Ok(Ok(reply)) => Ok(Reply::Segment {
            body: wire::encode_reply(&reply).into(),
        }),
        // Not known to be persisted: answer nothing (the connection
        // closes); the caller sees an unknown outcome and retries.
        Ok(Err(error)) => Err(TransportError::Protocol(error.to_string())),
        Err(error) => Err(TransportError::Protocol(error.to_string())),
    }
}

/// A production keeper's outputs: its enrollment, history keys and stamp
/// clock.
struct NodeOutputs {
    keeper: KeeperId,
    enrollment: RosterEntry,
    possession: [u8; 64],
    keys: HistoryKeys,
    clock: StampClock,
}

impl NodeOutputs {
    fn new(keeper: KeeperId, zone: &str, keys: HistoryKeys, stamp: StampSection) -> io::Result<Self> {
        if zone.is_empty() || zone.len() > u8::MAX as usize {
            return Err(invalid("a keeper zone is 1 to 255 bytes"));
        }
        let signer = keys.newest();
        let enrollment = RosterEntry {
            member: Member {
                keeper,
                key: signer.public_key(),
            },
            zone: zone.to_owned(),
            attestation: None,
        };
        let possession = super::journal::sign_possession(keeper, signer);
        Ok(Self {
            keeper,
            enrollment,
            possession,
            keys,
            clock: StampClock(stamp),
        })
    }
}

impl Outputs for NodeOutputs {
    /// L1-T: sign the challenge, this keeper and its clock bounds with the
    /// roster attestation key (the enrolled member key). A verifier needs
    /// `f + 1` of an anchor-set ensemble's stamps.
    fn stamp(&self, challenge: journal_history::Digest) -> Option<Stamp> {
        let bounds = self.clock.bounds()?;
        let signer = self.keys.newest();
        super::stamp::issue_stamp(self.keeper, challenge, bounds, |statement| {
            Some(signer.sign(statement))
        })
    }

    fn enrollment(&self) -> Option<(RosterEntry, [u8; 64])> {
        Some((self.enrollment.clone(), self.possession))
    }

    fn history_keys(&self) -> Option<&HistoryKeys> {
        Some(&self.keys)
    }
}

/// The keeper's realtime clock with an error bound, in microseconds since
/// the Unix epoch. On Linux the bound is the kernel's NTP `maxerror` (as
/// disciplined by chrony from the Amazon Time Sync Service) plus the
/// configured margin, and an unsynchronized clock signs nothing. Elsewhere
/// the margin is the whole bound.
#[derive(Clone, Copy, Debug)]
struct StampClock(StampSection);

impl StampClock {
    fn bounds(&self) -> Option<(i64, i64)> {
        let margin = i64::try_from(self.0.margin_ms.checked_mul(1_000)?).ok()?;
        let error = kernel_error_micros()?.checked_add(margin)?;
        if error < 0 || error as u64 > self.0.max_error_ms.saturating_mul(1_000) {
            return None;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        let now = i64::try_from(now.as_micros()).ok()?;
        let lower = now.checked_sub(error)?;
        let upper = now.checked_add(error)?;
        (lower > 0).then_some((lower, upper))
    }
}

/// The kernel's estimate of the realtime clock's maximum error.
#[cfg(target_os = "linux")]
fn kernel_error_micros() -> Option<i64> {
    // SAFETY: `ntp_adjtime` with `modes = 0` only reads the kernel's clock
    // state into the zeroed buffer.
    let mut timex: libc::timex = unsafe { std::mem::zeroed() };
    let state = unsafe { libc::ntp_adjtime(&mut timex) };
    if state < 0 || state == libc::TIME_ERROR || timex.status & libc::STA_UNSYNC != 0 {
        return None;
    }
    i64::try_from(timex.maxerror).ok()
}

#[cfg(not(target_os = "linux"))]
fn kernel_error_micros() -> Option<i64> {
    Some(0)
}

/// Hosted segments and the keeper's reachability, for the exporter.
async fn render_metrics(keeper: &KernelKeeper) -> String {
    use super::keeper::SegmentSource as _;

    let mut out = String::new();
    let (up, hosted, forgotten_leaves) = match keeper.source().await {
        Ok(source) => {
            let streams = source.streams();
            let forgotten = streams
                .iter()
                .filter_map(|stream| source.committed(*stream))
                .map(|view| view.forgotten.0.saturating_sub(view.base.0))
                .sum::<u64>();
            (1, streams.len() as u64, forgotten)
        }
        Err(_) => (0, 0, 0),
    };
    metrics::gauge(&mut out, "logkeeper_up", "Whether the keeper engine answers.", up);
    metrics::gauge(
        &mut out,
        "logkeeper_segments_hosted",
        "Segment copies this keeper holds.",
        hosted,
    );
    metrics::gauge(
        &mut out,
        "logkeeper_leaves_forgotten",
        "Leaves dropped by forget_leaves across hosted segments.",
        forgotten_leaves,
    );
    out
}
