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
    KeeperId,
    kernel::{
        Caller, CellId, IdentityId, JournalId, KeyDigest, NodeId, PoolId, Role, Scope,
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
    log::store::SegmentStore,
    metrics,
    kwire::{
        ALPN, Reply, Request, Transport, TransportError,
        codec::{read_reply, read_request, write_reply, write_request},
    },
};

pub use super::durability::SyncMode;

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

impl crate::stream::log::identity::IdentitySigner for NodeIdentity {
    fn keeper(&self) -> journal_contract::next::log::KeeperId {
        journal_contract::next::log::KeeperId(self.named.node.0)
    }

    /// Signs `context ‖ message` with the certificate's private key, under
    /// the first TLS 1.3 scheme the key supports.
    fn sign_identity(
        &self,
        context: &[u8],
        message: &[u8],
    ) -> io::Result<crate::stream::log::identity::IdentitySignature> {
        let key = Self::provider()
            .key_provider
            .load_private_key(self.key.clone_key())
            .map_err(display_error)?;
        let signer = key
            .choose_scheme(&[
                SignatureScheme::ED25519,
                SignatureScheme::ECDSA_NISTP256_SHA256,
                SignatureScheme::ECDSA_NISTP384_SHA384,
                SignatureScheme::RSA_PSS_SHA256,
            ])
            .ok_or_else(|| invalid("the identity key signs no TLS 1.3 scheme"))?;
        let signature = signer
            .sign(&crate::stream::log::identity::signed_message(context, message))
            .map_err(display_error)?;
        Ok(crate::stream::log::identity::IdentitySignature {
            chain: self.chain.iter().map(|c| c.as_ref().to_vec()).collect(),
            scheme: u16::from(signer.scheme()),
            signature,
        })
    }
}

impl NodeIdentity {
    /// Verifies other keepers' identity signatures against this node's
    /// trust anchors.
    pub fn identity_verifier(&self) -> CaIdentityVerifier {
        CaIdentityVerifier {
            roots: Arc::clone(&self.roots),
        }
    }
}

/// [`IdentityVerifier`](crate::stream::log::identity::IdentityVerifier)
/// over the cell's CA: the chain must reach the trust anchors at the
/// signing time, the leaf must carry the keeper role and name the keeper,
/// and the signature must verify under the leaf's key in the scheme given.
#[derive(Clone, Debug)]
pub struct CaIdentityVerifier {
    roots: Arc<RootCertStore>,
}

impl CaIdentityVerifier {
    pub fn new(roots: RootCertStore) -> Self {
        Self {
            roots: Arc::new(roots),
        }
    }
}

impl CaIdentityVerifier {
    /// What the leaf names, if its chain reaches the trust anchors at
    /// `at_ms` and `signature` verifies under it over `context ‖ message`.
    fn signed(
        &self,
        at_ms: u64,
        context: &[u8],
        message: &[u8],
        signature: &crate::stream::log::identity::IdentitySignature,
    ) -> Option<Named> {
        let (leaf, intermediates) = signature.chain.split_first()?;
        let leaf = CertificateDer::from(leaf.as_slice());
        let intermediates: Vec<CertificateDer<'_>> = intermediates
            .iter()
            .map(|c| CertificateDer::from(c.as_slice()))
            .collect();
        let algorithms = NodeIdentity::provider().signature_verification_algorithms;
        let parsed = ParsedCertificate::try_from(&leaf).ok()?;
        let at = UnixTime::since_unix_epoch(Duration::from_millis(at_ms));
        verify_server_cert_signed_by_trust_anchor(&parsed, &self.roots, &intermediates, at, algorithms.all)
            .ok()?;
        let named = named(&leaf).ok()?;
        let end_entity = webpki::EndEntityCert::try_from(&leaf).ok()?;
        let scheme = SignatureScheme::from(signature.scheme);
        let message = crate::stream::log::identity::signed_message(context, message);
        algorithms
            .mapping
            .iter()
            .filter(|(s, _)| *s == scheme)
            .flat_map(|(_, algs)| algs.iter())
            .any(|alg| {
                end_entity
                    .verify_signature(*alg, &message, &signature.signature)
                    .is_ok()
            })
            .then_some(named)
    }
}

impl crate::stream::log::identity::IdentityVerifier for CaIdentityVerifier {
    fn verify_identity(
        &self,
        keeper: journal_contract::next::log::KeeperId,
        at_ms: u64,
        context: &[u8],
        message: &[u8],
        signature: &crate::stream::log::identity::IdentitySignature,
    ) -> bool {
        self.signed(at_ms, context, message, signature)
            .is_some_and(|n| n.node.0 == keeper.0 && matches!(n.caller.role, Role::Keeper))
    }

    fn verify_node(
        &self,
        node: journal_contract::next::log::KeeperId,
        cell: &journal_contract::next::log::CellId,
        pool: &journal_contract::next::log::PoolId,
        at_ms: u64,
        context: &[u8],
        message: &[u8],
        signature: &crate::stream::log::identity::IdentitySignature,
    ) -> bool {
        self.signed(at_ms, context, message, signature).is_some_and(|n| {
            n.node.0 == node.0
                && matches!(n.caller.role, Role::Node)
                && n.caller.scope.cell == *cell
                && n.caller.scope.pool == *pool
        })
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

/// A keeper process's configuration (SPEC r4 §2): the keeper serves the
/// segment wire from a durable [`SegmentStore`] under `<data>/segments`.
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
    /// Keeper expiry (SPEC r4 §5.5): an empty segment with no append for
    /// this long is dropped to a tombstone. Hours; at least 60 × `q`.
    #[serde(default = "default_expiry_secs")]
    pub segment_expiry_secs: u64,
    /// Where the at-rest epoch keys come from: the storage domain's key
    /// home (`{"key_home": {...}}`), or, for development only and chosen
    /// by name, a local directory (`{"local_dev": DIR}`). A keeper without
    /// it refuses to start.
    #[serde(default)]
    pub epoch_keys: Option<EpochKeysConfig>,
    /// Advertise this keeper under `keeper/<cell>/` (SPEC r4 §5.1, §5.4),
    /// with its epoch report, day manifests and trim floors, and forget
    /// epochs whose every record is covered (§2.9, `forget_admitted`).
    /// With it the keeper stores no record before its first hint is
    /// published. Without it the keeper is reachable only through static
    /// node configuration, never forgets an epoch, and is invisible to the
    /// forget of keepers that advertise: a cell's keepers all advertise or
    /// none does.
    #[serde(default)]
    pub hints: Option<HintConfig>,
}

/// Where a keeper's at-rest epoch keys come from.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub enum EpochKeysConfig {
    /// The storage domain's key home (`keyhome`): production. Needs the
    /// `key-home` feature.
    KeyHome(KeyHomeConfig),
    /// `epoch::LocalEpochKeys` in this directory, off the data mount:
    /// development only. The keys sit on the keeper's host (not L6).
    LocalDev(PathBuf),
}

/// The storage domain's key home, as the Terraform output
/// `multi_logkeeper` names it: two unversioned key buckets, each beside a
/// replica of the domain's multi-Region KMS key, holding the keepers' epoch
/// keys at `keys/<domain>/logkeeper/<cell>/<pool>/epoch/<day>`.
///
/// The key home is named by the domain and keeps each cell's keys under
/// `keys/<domain>/logkeeper/<cell>/`. The keeper serves its own cell (its
/// certificate's `urn:logkeeper:cell`) and refuses every other
/// (`epoch::DomainEpochKeys`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyHomeConfig {
    /// The storage domain (`key_home_domain`).
    pub key_home_domain: String,
    /// The primary key bucket, in `kms_key_arn`'s region.
    pub primary_bucket_name: String,
    /// The secondary key bucket, in `kms_replica_arn`'s region.
    pub secondary_bucket_name: String,
    /// Must be `keys/<key_home_domain>/logkeeper/`: the keepers' prefix,
    /// checked so a mismatched domain is refused at start.
    pub key_prefix: String,
    /// The domain KMS key that wraps the epoch keys.
    pub kms_key_arn: String,
    /// Its replica in the secondary bucket's region, which unwraps while
    /// the primary's region is unavailable.
    pub kms_replica_arn: String,
}

/// A KMS key ARN, `arn:<partition>:kms:<region>:<account>:key/<id>`: its
/// region and its `key/<id>`.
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
            "epoch_keys.key_home.{field} must be a KMS key ARN naming its region: \
             arn:<partition>:kms:<region>:<account>:key/<id>"
        ))),
    }
}

impl KeyHomeConfig {
    /// The regions of the primary and the secondary key buckets, once the
    /// section is consistent.
    pub fn regions(&self) -> io::Result<(&str, &str)> {
        let domain = &self.key_home_domain;
        let one_segment = !domain.is_empty()
            && domain != "."
            && domain != ".."
            && domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        if !one_segment {
            return Err(invalid("epoch_keys.key_home.key_home_domain must be one path segment"));
        }
        if self.key_prefix != format!("keys/{domain}/logkeeper/") {
            return Err(invalid(format!(
                "epoch_keys.key_home.key_prefix {:?} is not keys/{domain}/logkeeper/",
                self.key_prefix
            )));
        }
        if self.primary_bucket_name.is_empty()
            || self.secondary_bucket_name.is_empty()
            || self.primary_bucket_name == self.secondary_bucket_name
        {
            return Err(invalid("epoch_keys.key_home needs two distinct key buckets"));
        }
        let (primary, key) = kms_arn(&self.kms_key_arn, "kms_key_arn")?;
        let (secondary, replica) = kms_arn(&self.kms_replica_arn, "kms_replica_arn")?;
        if key != replica {
            return Err(invalid(
                "epoch_keys.key_home.kms_replica_arn must name a replica of kms_key_arn (the same key/<id>)",
            ));
        }
        Ok((primary, secondary))
    }

    /// The key home's `EpochKeys` for the keeper of `cell`: `keyhome`'s
    /// `KeyHomeEpochKeys` over the two buckets and `AwsKms` on the key and
    /// its replica with the domain context, behind `DomainEpochKeys`.
    #[cfg(feature = "key-home")]
    pub async fn open(
        &self,
        cell: &str,
    ) -> io::Result<Arc<dyn crate::stream::log::epoch::EpochKeys>> {
        use keyhome::{AwsKms, KeyBucket, KeyHome, KeyHomeEpochKeys, ObjectStoreBucket, Versioning};

        let (primary_region, secondary_region) = self.regions()?;
        let bucket = |name: &str, region: &str| -> io::Result<Arc<dyn KeyBucket>> {
            let client = object_store::aws::AmazonS3Builder::from_env()
                .with_bucket_name(name)
                .with_region(region)
                .build()
                .map_err(|error| invalid(format!("the key bucket {name} does not open: {error}")))?;
            // Terraform keeps both key buckets unversioned; object_store
            // cannot tell, so the deployment declares it.
            Ok(Arc::new(ObjectStoreBucket::new(name, Arc::new(client), Versioning::Unknown)))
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
        // Wraps under the primary key; unwraps through the replica while
        // the primary's region is unavailable.
        let kms = AwsKms::with_replica(
            client(primary_region).await,
            self.kms_key_arn.clone(),
            client(secondary_region).await,
            self.kms_replica_arn.clone(),
            self.key_home_domain.clone(),
        );
        let keys = KeyHomeEpochKeys::new(Arc::new(home), Arc::new(kms));
        Ok(Arc::new(crate::stream::log::epoch::DomainEpochKeys::new(
            cell,
            self.key_home_domain.clone(),
            Arc::new(keys),
        )))
    }
}

/// Where and how a keeper advertises itself.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HintConfig {
    /// The cell this keeper serves.
    pub cell: String,
    /// The cell's bucket, `s3://<bucket>`.
    pub bucket: String,
    /// The `host:port` nodes reach this keeper at.
    pub advertise: String,
    /// How long a hint stays live; it is republished every third of it.
    #[serde(default = "default_hint_ttl_secs")]
    pub ttl_secs: u64,
}

fn default_hint_ttl_secs() -> u64 {
    30
}

fn default_expiry_secs() -> u64 {
    crate::stream::log::keeper::DEFAULT_EXPIRY_MS / 1000
}

fn default_capacity() -> usize {
    1 << 20
}

impl Config {
    pub fn read(path: &Path) -> io::Result<Self> {
        serde_json::from_slice(&std::fs::read(path)?).map_err(display_error)
    }

    /// Open the segment store and serve the segment wire on `listener`
    /// until `stop`, with the configured `epoch_keys`.
    pub async fn serve(self, listener: TcpListener, stop: CancellationToken) -> io::Result<()> {
        let keys = self.epoch_keys().await?;
        self.serve_with_keys(listener, stop, keys).await
    }

    /// The configured epoch keys. A config without `epoch_keys` is refused:
    /// the local directory is had only by naming `local_dev`.
    pub async fn epoch_keys(&self) -> io::Result<Arc<dyn crate::stream::log::epoch::EpochKeys>> {
        match &self.epoch_keys {
            None => Err(invalid(
                "a keeper needs epoch_keys: {\"key_home\": {...}} in production, \
                 or {\"local_dev\": DIR} for development",
            )),
            Some(EpochKeysConfig::LocalDev(dir)) => {
                if dir.starts_with(&self.data) {
                    return Err(invalid("epoch_keys.local_dev must not be under the data mount"));
                }
                Ok(Arc::new(crate::stream::log::epoch::LocalEpochKeys::new(dir)))
            }
            Some(EpochKeysConfig::KeyHome(home)) => self.key_home(home).await,
        }
    }

    #[cfg(feature = "key-home")]
    async fn key_home(
        &self,
        home: &KeyHomeConfig,
    ) -> io::Result<Arc<dyn crate::stream::log::epoch::EpochKeys>> {
        // The cell is the certificate's, the one serve_with_keys checks.
        let identity = NodeIdentity::load_with_ca(&self.certificate, &self.private_key, &self.ca)?;
        home.open(&identity.caller().scope.cell.to_string()).await
    }

    #[cfg(not(feature = "key-home"))]
    async fn key_home(
        &self,
        home: &KeyHomeConfig,
    ) -> io::Result<Arc<dyn crate::stream::log::epoch::EpochKeys>> {
        home.regions()?;
        Err(invalid("epoch_keys.key_home needs a keeper built with the key-home feature"))
    }

    /// [`Config::serve`] with the cell's key home for the epoch keys.
    pub async fn serve_with_keys(
        self,
        listener: TcpListener,
        stop: CancellationToken,
        keys: Arc<dyn crate::stream::log::epoch::EpochKeys>,
    ) -> io::Result<()> {
        use crate::stream::log::epoch::EpochCache;
        use crate::stream::log::store::StoreSettings;
        self.sync_mode.install();
        let identity =
            NodeIdentity::load_with_ca(&self.certificate, &self.private_key, &self.ca)?;
        let id = KeeperId(self.keeper.as_u128());
        if identity.node() != id || !matches!(identity.caller().role, Role::Keeper) {
            return Err(invalid("configured keeper does not match its certificate"));
        }
        if self.zone.is_empty() || self.zone.len() > usize::from(u8::MAX) {
            return Err(invalid("a keeper zone is 1 to 255 bytes"));
        }
        if crate::stream::log::hints::RESERVED.contains(&self.zone.as_str()) {
            return Err(invalid("a keeper zone may not be manifest or floors"));
        }
        let acceptor = identity.acceptor()?;
        let keeper = journal_contract::next::log::KeeperId(id.0);
        let cache = Arc::new(EpochCache::new(keys, keeper));
        let segments = Arc::new(
            SegmentStore::open(
                &self.data.join("segments"),
                StoreSettings {
                    keeper,
                    zone: self.zone.clone(),
                    quiet_ms: self.quiet_ms,
                    capacity: self.capacity,
                    expiry_ms: self.segment_expiry_secs.saturating_mul(1000),
                    // Fence replies are signed with the keeper's TLS
                    // identity, whose certificate names it (SPEC r4 §7.1).
                    identity: Some(Arc::new(identity.clone())),
                    // A genesis's predecessor is checked against the cell
                    // CA (SPEC r4 §3.2).
                    verifier: Some(Arc::new(identity.identity_verifier())),
                    announce_first: self.hints.is_some(),
                },
                Arc::clone(&cache),
            )
            .await?,
        );

        let mut background = JoinSet::new();
        if let Some(hints) = self.hints.clone() {
            use crate::stream::log::hints::{Advertiser, HintState, S3Hints};
            let bucket = hints
                .bucket
                .strip_prefix("s3://")
                .filter(|b| !b.is_empty() && !b.contains('/'))
                .ok_or_else(|| invalid("hints.bucket must be s3://<bucket>"))?
                .to_owned();
            let store = S3Hints::from_env(bucket).await;
            let advertiser = Advertiser {
                identity: Arc::new(identity.clone()),
                verifier: Arc::new(identity.identity_verifier()),
                cell: hints.cell,
                keeper,
                zone: self.zone.clone(),
                address: hints.advertise,
                state: HintState::Serving,
                ttl_ms: hints.ttl_secs.max(3).saturating_mul(1000),
                capacity: self.capacity,
            };
            let segments = Arc::clone(&segments);
            let stop = stop.clone();
            background.spawn(async move {
                let period = Duration::from_millis(advertiser.ttl_ms / 3);
                loop {
                    let now_ms = u64::try_from(crate::stream::log::store::wall_us() / 1000).unwrap_or(0);
                    // A failed round is retried next period: hints and
                    // forgetting are liveness only.
                    let _ = advertiser.round(&store, &segments, now_ms).await;
                    tokio::select! {
                        () = stop.cancelled() => return Ok::<_, io::Error>(()),
                        () = tokio::time::sleep(period) => {}
                    }
                }
            });
        }
        {
            // Plaintext in memory lives no longer than the keys (IDEAL §10).
            let segments = Arc::clone(&segments);
            let stop = stop.clone();
            let lease = cache.lease();
            background.spawn(async move {
                loop {
                    tokio::select! {
                        () = stop.cancelled() => return Ok::<_, io::Error>(()),
                        () = tokio::time::sleep(lease) => {
                            segments.revalidate().await;
                        }
                    }
                }
            });
        }
        if let Some(address) = self.metrics_listen {
            let listener = TcpListener::bind(address).await?;
            let segments = Arc::clone(&segments);
            let stop = stop.clone();
            background.spawn(async move {
                metrics::serve(listener, stop, move || {
                    let segments = Arc::clone(&segments);
                    async move { render_metrics(&segments) }
                })
                .await;
                Ok::<_, io::Error>(())
            });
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
                    let segments = Arc::clone(&segments);
                    connections.spawn(async move {
                        let _ = serve_connection(socket, acceptor, segments).await;
                    });
                }
            }
        };
        connections.shutdown().await;
        background.shutdown().await;
        result
    }
}

/// Live segments, for the exporter.
fn render_metrics(segments: &SegmentStore) -> String {
    let mut out = String::new();
    metrics::gauge(&mut out, "logkeeper_up", "Whether the keeper answers.", 1);
    metrics::gauge(
        &mut out,
        "logkeeper_segments_live",
        "Live segments this keeper holds.",
        segments.live() as u64,
    );
    #[cfg(feature = "key-home")]
    {
        metrics::family(
            &mut out,
            keyhome::metrics::SECONDARY_REPAIR_STUCK_TOTAL,
            "counter",
            "Repairs of a corrupt secondary key-home copy the secondary bucket refused; each needs an operator.",
        );
        out.push_str(&format!(
            "{} {}\n",
            keyhome::metrics::SECONDARY_REPAIR_STUCK_TOTAL,
            keyhome::metrics::secondary_repair_stuck()
        ));
    }
    out
}

/// One authenticated connection: derive the caller once, then decide its
/// segment requests concurrently and answer them in order. Any other
/// request closes the connection.
async fn serve_connection(
    socket: TcpStream,
    acceptor: TlsAcceptor,
    segments: Arc<SegmentStore>,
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
                    Some(Request::Segment { body }) => {
                        let caller = caller.clone();
                        let segments = Arc::clone(&segments);
                        running.push_back(async move {
                            answer_segment(Some(segments), &caller, body).await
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
    let sealer = match store.sealer(&request).await {
        Ok(sealer) => sealer,
        // No key, nothing stored: answer nothing; the writer retries.
        Err(error) => return Err(TransportError::Protocol(error.to_string())),
    };
    match tokio::task::spawn_blocking(move || store.step_sealed(&caller, request, sealer)).await {
        Ok(Ok(reply)) => Ok(Reply::Segment {
            body: wire::encode_reply(&reply).into(),
        }),
        // Not known to be persisted: answer nothing (the connection
        // closes); the caller sees an unknown outcome and retries.
        Ok(Err(error)) => Err(TransportError::Protocol(error.to_string())),
        Err(error) => Err(TransportError::Protocol(error.to_string())),
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use crate::stream::log::identity::{IdentitySigner, IdentityVerifier};
    use rcgen::{
        BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
        SanType,
    };

    fn ca() -> (Issuer<'static, KeyPair>, RootCertStore) {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(certificate.der().clone()).unwrap();
        (Issuer::new(params, key), roots)
    }

    fn keeper(issuer: &Issuer<'_, KeyPair>, roots: &RootCertStore, id: u128, role: &str) -> NodeIdentity {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        let uuid = uuid::Uuid::from_u128(id);
        params.subject_alt_names = [
            format!("urn:logkeeper:node:{uuid}"),
            "urn:logkeeper:cell:c".into(),
            "urn:logkeeper:pool:p".into(),
            format!("urn:logkeeper:role:{role}"),
        ]
        .into_iter()
        .map(|uri| SanType::URI(uri.try_into().unwrap()))
        .collect();
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let certificate = params.signed_by(&key, issuer).unwrap();
        NodeIdentity::new(
            vec![certificate.der().clone()],
            PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
            roots.clone(),
        )
        .unwrap()
    }

    fn now_ms() -> u64 {
        u64::try_from(crate::stream::log::store::wall_us() / 1000).unwrap()
    }

    #[test]
    fn identity_signatures_verify_only_for_the_named_keeper_under_the_cells_ca() {
        let (issuer, roots) = ca();
        let one = keeper(&issuer, &roots, 1, "keeper");
        let verifier = one.identity_verifier();
        let k1 = journal_contract::next::log::KeeperId(1);
        let k2 = journal_contract::next::log::KeeperId(2);
        assert_eq!(IdentitySigner::keeper(&one), k1);
        let signature = one.sign_identity(b"logkeeper/manifest/v1\0", b"m").unwrap();
        let now = now_ms();
        assert!(verifier.verify_identity(k1, now, b"logkeeper/manifest/v1\0", b"m", &signature));
        assert!(!verifier.verify_identity(k2, now, b"logkeeper/manifest/v1\0", b"m", &signature));
        assert!(!verifier.verify_identity(k1, now, b"logkeeper/other/v1\0", b"m", &signature));
        assert!(!verifier.verify_identity(k1, now, b"logkeeper/manifest/v1\0", b"n", &signature));
        let mut tampered = signature.clone();
        let last = tampered.signature.len() - 1;
        tampered.signature[last] ^= 1;
        assert!(!verifier.verify_identity(k1, now, b"logkeeper/manifest/v1\0", b"m", &tampered));
        // Another CA's keeper, or a non-keeper role, does not count.
        let (other_issuer, other_roots) = ca();
        let stranger = keeper(&other_issuer, &other_roots, 1, "keeper");
        let foreign = stranger.sign_identity(b"logkeeper/manifest/v1\0", b"m").unwrap();
        assert!(!verifier.verify_identity(k1, now, b"logkeeper/manifest/v1\0", b"m", &foreign));
        let node = keeper(&issuer, &roots, 1, "node");
        let by_node = node.sign_identity(b"logkeeper/manifest/v1\0", b"m").unwrap();
        assert!(!verifier.verify_identity(k1, now, b"logkeeper/manifest/v1\0", b"m", &by_node));
    }
    /// Fence replies are signed with the keeper's TLS identity and checked
    /// against the cell CA at their signed time. After the keeper renews
    /// its certificate under a new key, a certificate of replies signed
    /// before still verifies, and so does a proof over it.
    #[test]
    fn a_fence_certificate_survives_the_keepers_certificate_renewal() {
        use journal_contract::next::log::{
            CellId, DbId, DbRef, FenceCertificate, KeeperId, LOG_FORMAT, Lsn, Member, NodeId,
            PoolId, Predecessor, SegmentGenesis, SegmentRef, SignedFenced, chain_base,
        };
        let (issuer, roots) = ca();
        let (one, two) = (keeper(&issuer, &roots, 1, "keeper"), keeper(&issuer, &roots, 2, "keeper"));
        let verifier = one.identity_verifier();
        let segment = SegmentRef::new(SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c").unwrap(),
                pool: PoolId::new("p").unwrap(),
                db: DbId(1),
            },
            writer: [1; 32],
            writer_node: NodeId(1),
            segment_key: [2; 32],
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            members: (1..=3)
                .map(|k| Member {
                    keeper: KeeperId(k),
                    zone: format!("z{k}"),
                })
                .collect(),
            masking_base: Lsn(0),
            nonce: 1,
        });
        let at = now_ms();
        let base = chain_base(segment.id);
        let sign = |identity: &NodeIdentity, at_ms| {
            SignedFenced::sign(identity, segment.id, Lsn(0), base, at_ms).unwrap()
        };
        let old = FenceCertificate {
            replies: vec![sign(&one, at), sign(&two, at)],
        };
        assert_eq!(old.check(&segment, &verifier), Ok((Lsn(0), base, true)));
        // Keeper 1 renews: a new certificate under a new key.
        let renewed = keeper(&issuer, &roots, 1, "keeper");
        let fresh = FenceCertificate {
            replies: vec![sign(&renewed, at + 1), sign(&two, at + 1)],
        };
        assert_ne!(old.replies[0].signature.chain, fresh.replies[0].signature.chain);
        assert_eq!(fresh.check(&segment, &verifier), Ok((Lsn(0), base, true)));
        assert_eq!(old.check(&segment, &verifier), Ok((Lsn(0), base, true)));
        // Judged at its signed time: before the certificate existed, the
        // chain does not verify.
        let early = FenceCertificate {
            replies: vec![sign(&one, 1_000), sign(&two, at)],
        };
        assert!(early.check(&segment, &verifier).is_err());
        // A node (not keeper) certificate, or another CA's keeper, signs
        // no fence reply.
        let node = keeper(&issuer, &roots, 1, "node");
        let (other_issuer, other_roots) = ca();
        let stranger = keeper(&other_issuer, &other_roots, 1, "keeper");
        for impostor in [node, stranger] {
            let forged = FenceCertificate {
                replies: vec![sign(&impostor, at), sign(&two, at)],
            };
            assert!(forged.check(&segment, &verifier).is_err());
        }
    }
}

#[cfg(test)]
mod epoch_keys_config_tests {
    use super::*;

    fn config(epoch_keys: serde_json::Value) -> serde_json::Result<Config> {
        let mut json = serde_json::json!({
            "keeper": "00000000-0000-0000-0000-000000000001",
            "listen": "127.0.0.1:0",
            "data": "/var/lib/logkeeper/data",
            "zone": "a",
            "certificate": "/nonexistent/certificate.pem",
            "private_key": "/nonexistent/private-key.pem",
            "ca": "/nonexistent/ca.pem",
            "quiet_ms": 1000,
        });
        if !epoch_keys.is_null() {
            json["epoch_keys"] = epoch_keys;
        }
        serde_json::from_value(json)
    }

    /// As the Terraform output `multi_logkeeper` names them.
    fn key_home() -> serde_json::Value {
        serde_json::json!({ "key_home": {
            "key_home_domain": "prod-eu",
            "primary_bucket_name": "rtdb-keys-1-eu-west-1",
            "secondary_bucket_name": "rtdb-keys-1-eu-central-1",
            "key_prefix": "keys/prod-eu/logkeeper/",
            "kms_key_arn": "arn:aws:kms:eu-west-1:111122223333:key/mrk-0123",
            "kms_replica_arn": "arn:aws:kms:eu-central-1:111122223333:key/mrk-0123",
        }})
    }

    fn section(edit: impl FnOnce(&mut serde_json::Value)) -> KeyHomeConfig {
        let mut json = key_home();
        edit(&mut json["key_home"]);
        match config(json).unwrap().epoch_keys {
            Some(EpochKeysConfig::KeyHome(home)) => home,
            other => panic!("not a key home: {other:?}"),
        }
    }

    #[test]
    fn a_key_home_section_reads_the_terraform_output_and_its_bucket_regions() {
        let home = section(|_| {});
        assert_eq!(home.regions().unwrap(), ("eu-west-1", "eu-central-1"));
    }

    #[test]
    fn an_inconsistent_key_home_section_is_refused() {
        let refused = [
            section(|h| h["key_prefix"] = "keys/other/logkeeper/".into()),
            section(|h| h["key_home_domain"] = "a/b".into()),
            section(|h| {
                h["key_home_domain"] = "".into();
                h["key_prefix"] = "keys//logkeeper/".into();
            }),
            section(|h| h["secondary_bucket_name"] = "rtdb-keys-1-eu-west-1".into()),
            section(|h| h["kms_key_arn"] = "mrk-0123".into()),
            section(|h| {
                h["kms_replica_arn"] = "arn:aws:kms:eu-central-1:111122223333:key/mrk-9999".into();
            }),
        ];
        for home in refused {
            assert!(home.regions().is_err(), "{home:?}");
        }
        let mut unknown = key_home();
        unknown["key_home"]["bucket"] = "x".into();
        assert!(config(unknown).is_err(), "unknown fields are refused");
    }

    #[test]
    fn local_epoch_keys_are_chosen_by_name_only() {
        assert_eq!(
            config(serde_json::json!({ "local_dev": "/var/lib/logkeeper/epoch-keys" }))
                .unwrap()
                .epoch_keys,
            Some(EpochKeysConfig::LocalDev("/var/lib/logkeeper/epoch-keys".into()))
        );
        assert!(
            config(serde_json::json!("/var/lib/logkeeper/epoch-keys")).is_err(),
            "a bare directory no longer reads as local keys"
        );
    }

    #[tokio::test]
    async fn a_keeper_without_epoch_keys_or_with_local_keys_on_the_data_mount_refuses_to_start() {
        let none = config(serde_json::Value::Null).unwrap();
        assert!(none.epoch_keys().await.is_err());
        let on_data = config(serde_json::json!({ "local_dev": "/var/lib/logkeeper/data/keys" })).unwrap();
        assert!(on_data.epoch_keys().await.is_err());
        let local = config(serde_json::json!({ "local_dev": "/var/lib/logkeeper/epoch-keys" })).unwrap();
        assert!(local.epoch_keys().await.is_ok());
    }

    #[cfg(not(feature = "key-home"))]
    #[tokio::test]
    async fn a_key_home_without_the_feature_refuses_to_start() {
        let home = config(key_home()).unwrap();
        let error = home.epoch_keys().await.err().unwrap();
        assert!(error.to_string().contains("key-home feature"), "{error}");
    }

    #[cfg(feature = "key-home")]
    #[tokio::test]
    async fn a_key_home_opens_only_with_the_keepers_certificate() {
        // The cell comes from the certificate, which is missing here.
        assert!(config(key_home()).unwrap().epoch_keys().await.is_err());
    }

    #[cfg(feature = "key-home")]
    #[tokio::test]
    async fn an_opened_key_home_refuses_a_scope_of_another_cell_before_any_request() {
        use crate::stream::log::epoch::{EpochKeyError, EpochScope};
        // Opening reaches neither S3 nor KMS: the buckets declare their
        // versioning and the clients connect on first use.
        let keys = section(|_| {}).open("c").await.unwrap();
        let other = EpochScope {
            cell: "prod-eu".into(),
            pool: "p".into(),
        };
        assert!(matches!(keys.epoch_key(&other, 7).await, Err(EpochKeyError::Invalid(_))));
    }
}
