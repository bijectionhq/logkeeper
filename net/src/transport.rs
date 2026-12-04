//! The keeper wire over mutually authenticated TLS (ALPN `logkeeper/kernel/2`).
//!
//! Every node (database node, repairer, keeper) holds one certificate whose
//! URI SANs name it:
//!
//! - `urn:logkeeper:node:<uuid>`
//! - `urn:logkeeper:cell:<cell>` and `urn:logkeeper:pool:<pool>`
//!
//! That triple is the whole identity (IDEAL L7): a certificate names who is
//! speaking, never what it may do. Keepers are the reserved pool `keepers`
//! (`PoolId::KEEPERS`). A `urn:logkeeper:role:` SAN means nothing and is
//! ignored.
//!
//! The keeper derives the request's [`Caller`] from the authenticated peer
//! certificate alone (`caller`); no message carries an identity as proof.
//! It serves only callers of its own cell ([`serve_connection`]); what a
//! caller may do to a segment follows from the segment's pool
//! (`keeper::in_scope`, behind [`SegmentService`]).
//! `Caller.key` is the SHA-256 of the certificate's SubjectPublicKeyInfo
//! (`Transport::identity_id`), and `Caller.node` is the certificate's node UUID.
//!
//! Clients reach keepers through a [`Discovery`] (`<uuid>.<domain>:5448` in
//! DNS deployments) and check that the answering certificate names the
//! keeper they asked for in the `keepers` pool.

use std::{collections::HashMap, io, path::PathBuf, sync::Arc, time::Duration};

use futures::{StreamExt, stream::FuturesOrdered};
use logkeeper_contract::BoxFuture;
use logkeeper_contract::next::log::KeeperId;
use logkeeper_contract::next::log::SignKind;
use logkeeper_contract::next::log::identity::{
    IdentitySignature, IdentitySigner, IdentityVerifier, signed_message,
};
use logkeeper_contract::next::{Caller, CellId, IdentityId, NodeId, Scope};
use logkeeper_proto::kwire::{ALPN, Reply, Request};
use parking_lot::{Mutex, RwLock};
use sha2::{Digest as _, Sha256};
use tokio::{net::TcpStream, sync::mpsc, time::timeout};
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
        pki_types::{CertificateDer, ServerName, UnixTime},
        server::{ParsedCertificate, WebPkiClientVerifier},
        version::TLS13,
    },
};
#[cfg(test)]
use {logkeeper_contract::next::PoolId, tokio_rustls::rustls::pki_types::PrivateKeyDer};

use crate::certificate::{Named, NodeIdentity, caller, display_error, invalid, named, parse_node};
use crate::kwire::{Transport, TransportError, read_reply, read_request, write_reply, write_request};
use crate::segment::{SegmentService, answer_segment};

/// The port every keeper serves the kernel wire on.
pub const KEEPER_PORT: u16 = 5448;
/// A DNS discovery domain: keeper `<uuid>` is at `<uuid>.<domain>:5448`.
pub const DISCOVERY_ENV: &str = "LOGKEEPER_DISCOVERY";
/// A static keeper list, `<uuid>@<host:port>,...`; it wins over DNS.
pub const KEEPERS_ENV: &str = "LOGKEEPER_KEEPERS";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const FRAME_TIMEOUT: Duration = Duration::from_secs(60);
const IDLE_PER_KEEPER: usize = 8;
/// Requests one connection decides concurrently, answered in order.
const SERVER_PIPELINE: usize = 64;

// ---------------------------------------------------------------------------
// TLS configuration of a node identity (the identity itself: `certificate`)
// ---------------------------------------------------------------------------

impl NodeIdentity {
    fn provider() -> Arc<rustls::crypto::CryptoProvider> {
        Arc::new(ring::default_provider())
    }

    /// The TLS 1.3 client configuration this identity dials keepers with:
    /// its chain as the client certificate, and only `keepers`-pool server
    /// certificates under its trust anchors accepted.
    pub fn connector(&self) -> io::Result<TlsConnector> {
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

    /// The TLS 1.3 server configuration a keeper serves with: refused
    /// unless this identity is in the `keepers` pool; every client must
    /// present a certificate under the trust anchors.
    pub fn acceptor(&self) -> io::Result<TlsAcceptor> {
        if !self.named.is_keeper() {
            return Err(invalid("a keeper serves with a `keepers`-pool certificate"));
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

impl IdentitySigner for NodeIdentity {
    fn keeper(&self) -> logkeeper_contract::next::log::KeeperId {
        logkeeper_contract::next::log::KeeperId(self.named.node.0)
    }

    /// Signs `kind.context() ‖ bytes` with the certificate's private key, under
    /// the first TLS 1.3 scheme the key supports.
    fn sign(
        &self,
        kind: SignKind,
        bytes: &[u8],
    ) -> io::Result<IdentitySignature> {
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
            .sign(&signed_message(kind, bytes))
            .map_err(display_error)?;
        Ok(IdentitySignature {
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

/// Hot-reloading wrapper around a node or keeper [`NodeIdentity`] (`IDEAL.md` §0.3 item 2).
///
/// Re-reads the PEM certificate, private key, and CA bundle whenever their bytes
/// change on disk. Refuses any reload that fails to parse, fails TLS validation,
/// or changes `(node, scope)`, keeping the last valid identity active.
pub struct ReloadingIdentity {
    cert: PathBuf,
    key: PathBuf,
    ca: PathBuf,
    expected_node: KeeperId,
    expected_scope: Scope,
    current: RwLock<IdentitySnapshot>,
}

struct IdentitySnapshot {
    identity: NodeIdentity,
    acceptor: Option<TlsAcceptor>,
    fingerprint: [u8; 32],
}

fn pem_fingerprint(cert: &[u8], key: &[u8], ca: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in [cert, key, ca] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}

impl ReloadingIdentity {
    /// Load and validate the initial identity from disk.
    pub fn load(cert: PathBuf, key: PathBuf, ca: PathBuf) -> io::Result<Self> {
        let cert_bytes = std::fs::read(&cert)?;
        let key_bytes = std::fs::read(&key)?;
        let ca_bytes = std::fs::read(&ca)?;
        let identity = NodeIdentity::from_pem_bytes(&cert_bytes, &key_bytes, &ca_bytes)?;
        let acceptor = if identity.named.is_keeper() {
            Some(identity.acceptor()?)
        } else {
            let _ = identity.connector()?;
            None
        };
        let expected_node = identity.node();
        let expected_scope = identity.caller().scope.clone();
        let fingerprint = pem_fingerprint(&cert_bytes, &key_bytes, &ca_bytes);
        Ok(Self {
            cert,
            key,
            ca,
            expected_node,
            expected_scope,
            current: RwLock::new(IdentitySnapshot {
                identity,
                acceptor,
                fingerprint,
            }),
        })
    }

    /// Snapshot of the currently active identity.
    pub fn current(&self) -> NodeIdentity {
        self.current.read().identity.clone()
    }

    /// The currently active TLS acceptor (`keepers` pool only).
    pub fn acceptor(&self) -> io::Result<TlsAcceptor> {
        self.current
            .read()
            .acceptor
            .clone()
            .ok_or_else(|| invalid("a keeper serves with a `keepers`-pool certificate"))
    }

    /// Check the certificate, private key, and CA files on disk; if their bytes
    /// changed, validate and atomically swap the active identity.
    ///
    /// Returns `Ok(true)` if a new identity was installed, `Ok(false)` if the
    /// files were unchanged, or `Err` if reading/validating failed (in which
    /// case the previous valid identity remains active).
    pub fn reload(&self) -> io::Result<bool> {
        let cert_bytes = std::fs::read(&self.cert)?;
        let key_bytes = std::fs::read(&self.key)?;
        let ca_bytes = std::fs::read(&self.ca)?;
        let fingerprint = pem_fingerprint(&cert_bytes, &key_bytes, &ca_bytes);
        if self.current.read().fingerprint == fingerprint {
            return Ok(false);
        }
        let identity = NodeIdentity::from_pem_bytes(&cert_bytes, &key_bytes, &ca_bytes)?;
        if identity.node() != self.expected_node
            || identity.caller().scope != self.expected_scope
        {
            return Err(invalid(
                "reloaded certificate must keep the same node, cell, and pool",
            ));
        }
        let acceptor = if self.expected_scope.pool.is_keepers() {
            Some(identity.acceptor()?)
        } else {
            let _ = identity.connector()?;
            None
        };
        *self.current.write() = IdentitySnapshot {
            identity,
            acceptor,
            fingerprint,
        };
        Ok(true)
    }
}

impl IdentitySigner for ReloadingIdentity {
    fn keeper(&self) -> logkeeper_contract::next::log::KeeperId {
        logkeeper_contract::next::log::KeeperId(self.expected_node.0)
    }

    fn sign(
        &self,
        kind: SignKind,
        bytes: &[u8],
    ) -> io::Result<IdentitySignature> {
        self.current.read().identity.sign(kind, bytes)
    }
}

impl IdentityVerifier for ReloadingIdentity {
    fn verify_identity(
        &self,
        keeper: logkeeper_contract::next::log::KeeperId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        self.current
            .read()
            .identity
            .identity_verifier()
            .verify_identity(keeper, at_ms, kind, bytes, signature)
    }

    fn verify_node(
        &self,
        node: logkeeper_contract::next::log::KeeperId,
        cell: &logkeeper_contract::next::log::CellId,
        pool: &logkeeper_contract::next::log::PoolId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        self.current
            .read()
            .identity
            .identity_verifier()
            .verify_node(node, cell, pool, at_ms, kind, bytes, signature)
    }
}

/// [`IdentityVerifier`]
/// over the cell's CA: the chain must reach the trust anchors at the
/// signing time, the leaf must be in the `keepers` pool and name the keeper,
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
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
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
        let message = signed_message(kind, bytes);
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

impl IdentityVerifier for CaIdentityVerifier {
    fn verify_identity(
        &self,
        keeper: logkeeper_contract::next::log::KeeperId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        self.signed(at_ms, kind, bytes, signature)
            .is_some_and(|n| n.node.0 == keeper.0 && n.is_keeper())
    }

    fn verify_node(
        &self,
        node: logkeeper_contract::next::log::KeeperId,
        cell: &logkeeper_contract::next::log::CellId,
        pool: &logkeeper_contract::next::log::PoolId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        self.signed(at_ms, kind, bytes, signature).is_some_and(|n| {
            n.node.0 == node.0
                && n.caller.scope.cell == *cell
                && n.caller.scope.pool == *pool
        })
    }
}

/// A keeper's server certificate must chain to the trust anchors and be in
/// the `keepers` pool. Which keeper it names is checked after the handshake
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
            Ok(named) if named.is_keeper() => {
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
            Some(named) if named.node == keeper && named.is_keeper() => {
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
    /// opened afterwards presents the new chain. Active segments and
    /// sessions are untouched, because the caller keepers derive (key
    /// digest, node, scope) is the same.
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
                "a renewal names the same node, cell and pool",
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
// Keeper connections
// ---------------------------------------------------------------------------

/// The connection-level gate (IDEAL L7): every segment-wire request is a
/// writer's or reader's, allowed to a caller of the keeper's own cell; the
/// segment's pool then decides each request (`keeper::in_scope`). The keeper
/// has no keeper-only and no admin requests, so no pool (not `keepers`, not
/// `control`) is granted anything more.
fn admit(cell: &CellId, caller: &Caller) -> io::Result<()> {
    if caller.scope.cell != *cell {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the peer certificate names another cell",
        ));
    }
    Ok(())
}

/// One authenticated connection: derive the caller once, refuse it unless
/// it is of this keeper's `cell`, then decide its segment requests
/// concurrently and answer them in order. Any other request closes the
/// connection.
///
/// The keeper's accept loop calls it once per accepted socket, with the
/// acceptor of its current identity (`ReloadingIdentity::acceptor`) and its
/// segment store as the `service`.
pub async fn serve_connection(
    socket: TcpStream,
    acceptor: TlsAcceptor,
    cell: &CellId,
    service: Arc<dyn SegmentService>,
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
    admit(cell, &caller)?;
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
                        let service = Arc::clone(&service);
                        running.push_back(async move {
                            answer_segment(Some(service), &caller, body).await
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

#[cfg(test)]
mod identity_tests {
    use super::*;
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

    /// A certificate in cell `c` and `pool` (`keepers` for a keeper).
    fn keeper(issuer: &Issuer<'_, KeyPair>, roots: &RootCertStore, id: u128, pool: &str) -> NodeIdentity {
        issue(issuer, roots, id, "c", pool, &[])
    }

    /// A certificate naming `{cell, pool, node}` and any `extra` URI SANs.
    fn issue(
        issuer: &Issuer<'_, KeyPair>,
        roots: &RootCertStore,
        id: u128,
        cell: &str,
        pool: &str,
        extra: &[&str],
    ) -> NodeIdentity {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        let uuid = uuid::Uuid::from_u128(id);
        params.subject_alt_names = [
            format!("urn:logkeeper:node:{uuid}"),
            format!("urn:logkeeper:cell:{cell}"),
            format!("urn:logkeeper:pool:{pool}"),
        ]
        .into_iter()
        .chain(extra.iter().map(|uri| (*uri).to_owned()))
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
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        u64::try_from(now.as_millis()).unwrap()
    }

    #[test]
    fn identity_signatures_verify_only_for_the_named_keeper_under_the_cells_ca() {
        let (issuer, roots) = ca();
        let one = keeper(&issuer, &roots, 1, PoolId::KEEPERS);
        let verifier = one.identity_verifier();
        let k1 = logkeeper_contract::next::log::KeeperId(1);
        let k2 = logkeeper_contract::next::log::KeeperId(2);
        assert_eq!(IdentitySigner::keeper(&one), k1);
        let signature = one.sign(SignKind::Fenced, b"m").unwrap();
        let now = now_ms();
        assert!(verifier.verify_identity(k1, now, SignKind::Fenced, b"m", &signature));
        assert!(!verifier.verify_identity(k2, now, SignKind::Fenced, b"m", &signature));
        assert!(!verifier.verify_identity(k1, now, SignKind::Attestation, b"m", &signature));
        assert!(!verifier.verify_identity(k1, now, SignKind::Fenced, b"n", &signature));
        let mut tampered = signature.clone();
        let last = tampered.signature.len() - 1;
        tampered.signature[last] ^= 1;
        assert!(!verifier.verify_identity(k1, now, SignKind::Fenced, b"m", &tampered));
        // Another CA's keeper, or a certificate outside the `keepers` pool, does not count.
        let (other_issuer, other_roots) = ca();
        let stranger = keeper(&other_issuer, &other_roots, 1, PoolId::KEEPERS);
        let foreign = stranger.sign(SignKind::Fenced, b"m").unwrap();
        assert!(!verifier.verify_identity(k1, now, SignKind::Fenced, b"m", &foreign));
        let node = keeper(&issuer, &roots, 1, "p");
        let by_node = node.sign(SignKind::Fenced, b"m").unwrap();
        assert!(!verifier.verify_identity(k1, now, SignKind::Fenced, b"m", &by_node));
    }

    #[test]
    fn a_fence_certificate_survives_the_keepers_certificate_renewal() {
        use logkeeper_contract::next::log::{
            CellId, DbId, DbRef, FenceCertificate, KeeperId, LOG_FORMAT, Lsn, Member, NodeId,
            PoolId, Predecessor, SegmentGenesis, SegmentRef, SignedFenced, chain_base,
        };
        let (issuer, roots) = ca();
        let (one, two) = (keeper(&issuer, &roots, 1, PoolId::KEEPERS), keeper(&issuer, &roots, 2, PoolId::KEEPERS));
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
        let renewed = keeper(&issuer, &roots, 1, PoolId::KEEPERS);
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
        // A node certificate (pool `p`, not `keepers`), or another CA's
        // keeper, signs no fence reply.
        let node = keeper(&issuer, &roots, 1, "p");
        let (other_issuer, other_roots) = ca();
        let stranger = keeper(&other_issuer, &other_roots, 1, PoolId::KEEPERS);
        for impostor in [node, stranger] {
            let forged = FenceCertificate {
                replies: vec![sign(&impostor, at), sign(&two, at)],
            };
            assert!(forged.check(&segment, &verifier).is_err());
        }
    }

    fn ca_pem() -> (Issuer<'static, KeyPair>, String, RootCertStore) {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        let pem = certificate.pem();
        let mut roots = RootCertStore::empty();
        roots.add(certificate.der().clone()).unwrap();
        (Issuer::new(params, key), pem, roots)
    }

    fn cert_pem(
        issuer: &Issuer<'_, KeyPair>,
        id: u128,
        pool: &str,
    ) -> (String, String) {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        let uuid = uuid::Uuid::from_u128(id);
        params.subject_alt_names = [
            format!("urn:logkeeper:node:{uuid}"),
            "urn:logkeeper:cell:c".into(),
            format!("urn:logkeeper:pool:{pool}"),
        ]
        .into_iter()
        .map(|uri| SanType::URI(uri.try_into().unwrap()))
        .collect();
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let certificate = params.signed_by(&key, issuer).unwrap();
        (certificate.pem(), key.serialize_pem())
    }

    #[test]
    fn reloading_identity_swaps_on_file_change_and_rejects_corrupt_or_mismatched() {
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        let ca_path = dir.path().join("ca.pem");

        let (issuer, ca_pem_str, _) = ca_pem();
        let (cert1, key1) = cert_pem(&issuer, 1, PoolId::KEEPERS);
        std::fs::write(&ca_path, &ca_pem_str).unwrap();
        std::fs::write(&cert_path, &cert1).unwrap();
        std::fs::write(&key_path, &key1).unwrap();

        let reloading =
            ReloadingIdentity::load(cert_path.clone(), key_path.clone(), ca_path.clone()).unwrap();
        let k1 = logkeeper_contract::next::log::KeeperId(1);
        let sig1 = reloading.sign(SignKind::Fenced, b"before").unwrap();
        assert!(reloading.verify_identity(k1, now_ms(), SignKind::Fenced, b"before", &sig1));
        assert!(!reloading.reload().unwrap());

        // Renewed cert + new key for the same keeper swaps cleanly.
        let (cert2, key2) = cert_pem(&issuer, 1, PoolId::KEEPERS);
        std::fs::write(&cert_path, &cert2).unwrap();
        std::fs::write(&key_path, &key2).unwrap();
        assert!(reloading.reload().unwrap());
        let sig2 = reloading.sign(SignKind::Fenced, b"after").unwrap();
        assert_ne!(sig1.chain, sig2.chain);
        // Both old and new signatures verify against the cell CA.
        assert!(reloading.verify_identity(k1, now_ms(), SignKind::Fenced, b"before", &sig1));
        assert!(reloading.verify_identity(k1, now_ms(), SignKind::Fenced, b"after", &sig2));

        // Corrupt / partial PEM on disk is refused and keeps sig2's active identity.
        std::fs::write(&cert_path, "-----BEGIN CERTIFICATE-----\ntruncated").unwrap();
        assert!(reloading.reload().is_err());
        let sig_still = reloading.sign(SignKind::Fenced, b"still").unwrap();
        assert_eq!(sig_still.chain, sig2.chain);

        // Wrong node UUID or wrong pool are refused, keeping sig2's identity.
        for (bad_id, bad_pool) in [(2, PoolId::KEEPERS), (1, "p")] {
            let (bad_cert, bad_key) = cert_pem(&issuer, bad_id, bad_pool);
            std::fs::write(&cert_path, &bad_cert).unwrap();
            std::fs::write(&key_path, &bad_key).unwrap();
            assert!(reloading.reload().is_err());
            assert_eq!(
                reloading.sign(SignKind::Fenced, b"unchanged").unwrap().chain,
                sig2.chain
            );
        }
    }

    #[test]
    fn identity_is_cell_pool_node_and_a_role_san_is_ignored() {
        let (issuer, roots) = ca();
        let plain = issue(&issuer, &roots, 7, "c", "p", &[]);
        assert_eq!(plain.node(), KeeperId(7));
        assert_eq!(plain.caller().scope.cell.as_str(), "c");
        assert_eq!(plain.caller().scope.pool.as_str(), "p");
        assert!(!plain.named.is_keeper());
        // A leftover role SAN changes nothing: it neither grants keeper
        // standing nor is required.
        let claims = issue(&issuer, &roots, 7, "c", "p", &["urn:logkeeper:role:keeper"]);
        assert_eq!(claims.caller().scope, plain.caller().scope);
        assert_eq!(claims.node(), plain.node());
        assert!(!claims.named.is_keeper());
        assert!(claims.acceptor().is_err());
        let keeper = issue(&issuer, &roots, 8, "c", PoolId::KEEPERS, &["urn:logkeeper:role:node"]);
        assert!(keeper.named.is_keeper());
        assert!(keeper.acceptor().is_ok());
    }

    #[test]
    fn node_attestations_verify_only_from_the_databases_pool() {
        let (issuer, roots) = ca();
        let verifier = keeper(&issuer, &roots, 1, PoolId::KEEPERS).identity_verifier();
        let (c, p, q) = (
            CellId::new("c").unwrap(),
            PoolId::new("p").unwrap(),
            PoolId::new("q").unwrap(),
        );
        let keepers = PoolId::new(PoolId::KEEPERS).unwrap();
        let node = logkeeper_contract::next::log::KeeperId(5);
        let now = now_ms();
        let attest = |identity: &NodeIdentity| identity.sign(SignKind::Attestation, b"a").unwrap();
        let in_p = attest(&keeper(&issuer, &roots, 5, "p"));
        assert!(verifier.verify_node(node, &c, &p, now, SignKind::Attestation, b"a", &in_p));
        assert!(!verifier.verify_node(node, &c, &q, now, SignKind::Attestation, b"a", &in_p));
        let other_cell = CellId::new("d").unwrap();
        assert!(!verifier.verify_node(node, &other_cell, &p, now, SignKind::Attestation, b"a", &in_p));
        // A keeper's certificate attests for no database of another pool.
        let by_keeper = attest(&keeper(&issuer, &roots, 5, PoolId::KEEPERS));
        assert!(!verifier.verify_node(node, &c, &p, now, SignKind::Attestation, b"a", &by_keeper));
        assert!(verifier.verify_node(node, &c, &keepers, now, SignKind::Attestation, b"a", &by_keeper));
    }

    #[test]
    fn a_client_refuses_a_node_pool_server_certificate() {
        let (issuer, roots) = ca();
        // A node certificate (pool `p`) never passes as a keeper.
        let node = keeper(&issuer, &roots, 10, "p");
        let verifier = KeeperVerifier {
            roots: Arc::new(roots),
            algorithms: NodeIdentity::provider().signature_verification_algorithms,
        };
        let name = ServerName::try_from("logkeeper").unwrap();
        let leaf = node.chain[0].clone();
        assert!(
            verifier
                .verify_server_cert(&leaf, &[], &name, &[], UnixTime::now())
                .is_err()
        );
    }
}
