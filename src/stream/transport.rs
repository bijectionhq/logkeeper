//! The kernel wire over mutually authenticated TLS (ALPN `logkeeper/kernel/2`).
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
//! It serves only callers of its own cell; what a caller may do to a
//! segment follows from the segment's pool (`keeper::in_scope`).
//! `Caller.key` is the SHA-256 of the certificate's SubjectPublicKeyInfo
//! (`Transport::identity_id`), and `Caller.node` is the certificate's node UUID.
//!
//! Clients reach keepers through a [`Discovery`] (`<uuid>.<domain>:5448` in
//! DNS deployments) and check that the answering certificate names the
//! keeper they asked for in the `keepers` pool.

use std::{
    collections::HashMap,
    fmt, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use futures::{StreamExt, stream::FuturesOrdered};
use logkeeper_contract::BoxFuture;
use logkeeper_contract::next::log::SignKind;
use logkeeper_contract::next::log::KeeperId;
use logkeeper_contract::next::{Caller, CellId, IdentityId, KeyDigest, NodeId, PoolId, Scope};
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
}

impl fmt::Display for CallerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => formatter.write_str("malformed peer certificate"),
            Self::Missing(kind) => write!(formatter, "missing urn:logkeeper:{kind} SAN"),
            Self::Duplicate(kind) => write!(formatter, "duplicate urn:logkeeper:{kind} SAN"),
            Self::Invalid(kind) => write!(formatter, "invalid urn:logkeeper:{kind} SAN"),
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

impl Named {
    /// Whether the certificate is a keeper's: its pool is `keepers`.
    pub fn is_keeper(&self) -> bool {
        self.caller.scope.pool.is_keepers()
    }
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
            // Retired: a certificate names no role (IDEAL L7). Ignored.
            "role" => {}
            _ => return Err(CallerError::Invalid("kind")),
        }
    }
    let node = node.ok_or(CallerError::Missing("node"))?;
    let scope = Scope {
        cell: cell.ok_or(CallerError::Missing("cell"))?,
        pool: pool.ok_or(CallerError::Missing("pool"))?,
    };
    Ok(Named {
        node,
        caller: Caller {
            key,
            scope,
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
        let cert_bytes = std::fs::read(cert)?;
        let key_bytes = std::fs::read(key)?;
        let ca_bytes = std::fs::read(ca)?;
        Self::from_pem_bytes(&cert_bytes, &key_bytes, &ca_bytes)
    }

    /// Parse a PEM certificate chain, private key, and CA bundle from bytes.
    pub fn from_pem_bytes(cert: &[u8], key: &[u8], ca: &[u8]) -> io::Result<Self> {
        let chain = CertificateDer::pem_slice_iter(cert)
            .collect::<Result<Vec<_>, _>>()
            .map_err(display_error)?;
        let key = PrivateKeyDer::from_pem_slice(key).map_err(display_error)?;
        let mut roots = RootCertStore::empty();
        for certificate in CertificateDer::pem_slice_iter(ca) {
            roots
                .add(certificate.map_err(display_error)?)
                .map_err(display_error)?;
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

impl crate::stream::log::identity::IdentitySigner for NodeIdentity {
    fn keeper(&self) -> logkeeper_contract::next::log::KeeperId {
        logkeeper_contract::next::log::KeeperId(self.named.node.0)
    }

    /// Signs `kind.context() ‖ bytes` with the certificate's private key, under
    /// the first TLS 1.3 scheme the key supports.
    fn sign(
        &self,
        kind: SignKind,
        bytes: &[u8],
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
            .sign(&crate::stream::log::identity::signed_message(kind, bytes))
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

impl crate::stream::log::identity::IdentitySigner for ReloadingIdentity {
    fn keeper(&self) -> logkeeper_contract::next::log::KeeperId {
        logkeeper_contract::next::log::KeeperId(self.expected_node.0)
    }

    fn sign(
        &self,
        kind: SignKind,
        bytes: &[u8],
    ) -> io::Result<crate::stream::log::identity::IdentitySignature> {
        self.current.read().identity.sign(kind, bytes)
    }
}

impl crate::stream::log::identity::IdentityVerifier for ReloadingIdentity {
    fn verify_identity(
        &self,
        keeper: logkeeper_contract::next::log::KeeperId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &crate::stream::log::identity::IdentitySignature,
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
        signature: &crate::stream::log::identity::IdentitySignature,
    ) -> bool {
        self.current
            .read()
            .identity
            .identity_verifier()
            .verify_node(node, cell, pool, at_ms, kind, bytes, signature)
    }
}

/// [`IdentityVerifier`](crate::stream::log::identity::IdentityVerifier)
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
        let message = crate::stream::log::identity::signed_message(kind, bytes);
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
        keeper: logkeeper_contract::next::log::KeeperId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &crate::stream::log::identity::IdentitySignature,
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
        signature: &crate::stream::log::identity::IdentitySignature,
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

fn default_identity_reload_ms() -> u64 {
    1000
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
    /// Keeper expiry: an empty segment with no append for this long is dropped
    /// to a tombstone. Hours; at least 60 × `q`.
    #[serde(default = "default_expiry_secs")]
    pub segment_expiry_secs: u64,
    /// Advertise this keeper under `keeper/<cell>/` (liveness hints only).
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

    /// Open the segment store (ciphertext only, zero keys) and serve the
    /// segment wire on `listener` until `stop`, hot-reloading the identity
    /// whenever its certificate, private key, or CA files change on disk.
    pub async fn serve(self, listener: TcpListener, stop: CancellationToken) -> io::Result<()> {
        use crate::stream::log::store::StoreSettings;
        self.sync_mode.install();
        let reloading = Arc::new(ReloadingIdentity::load(
            self.certificate.clone(),
            self.private_key.clone(),
            self.ca.clone(),
        )?);
        let identity = reloading.current();
        let id = KeeperId(self.keeper.as_u128());
        if identity.node() != id || !identity.named.is_keeper() {
            return Err(invalid("configured keeper does not match its certificate"));
        }
        let cell = identity.caller().scope.cell.clone();
        if let Some(hints) = &self.hints
            && hints.cell != cell.as_str()
        {
            return Err(invalid("hints.cell must equal the certificate's cell"));
        }
        if self.zone.is_empty() || self.zone.len() > usize::from(u8::MAX) {
            return Err(invalid("a keeper zone is 1 to 255 bytes"));
        }
        let _ = reloading.acceptor()?;
        let keeper = logkeeper_contract::next::log::KeeperId(id.0);
        let segments = Arc::new(SegmentStore::open(
            &self.data.join("segments"),
            StoreSettings {
                keeper,
                zone: self.zone.clone(),
                quiet_ms: self.quiet_ms,
                capacity: self.capacity,
                expiry_ms: self.segment_expiry_secs.saturating_mul(1000),
                identity: Some(Arc::clone(&reloading) as Arc<dyn crate::stream::log::identity::IdentitySigner>),
                verifier: Some(Arc::clone(&reloading) as Arc<dyn crate::stream::log::identity::IdentityVerifier>),
                cell: Some(cell.clone()),
            },
        )?);

        let mut background = JoinSet::new();
        {
            let reloading = Arc::clone(&reloading);
            let stop = stop.clone();
            let period = Duration::from_millis(self.identity_reload_ms.max(10));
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
        if let Some(hints) = self.hints.clone() {
            use crate::stream::log::hints::{Advertiser, HintState, S3Hints};
            let (store, address) = match (&hints.bucket, &hints.directory, hints.advertise) {
                (Some(bucket), None, Some(address)) => {
                    let bucket = bucket.strip_prefix("s3://")
                        .filter(|bucket| !bucket.is_empty() && !bucket.contains('/'))
                        .ok_or_else(|| invalid("hints.bucket must be s3://<bucket>"))?;
                    (Some(S3Hints::from_env(bucket.to_owned()).await), address)
                }
                (None, Some(directory), None) => {
                    let address = listener.local_addr()?;
                    if !directory.is_absolute() || !address.ip().is_loopback() {
                        return Err(invalid("hints.directory requires an absolute path and a loopback listener"));
                    }
                    (None, address.to_string())
                }
                _ => return Err(invalid("a keeper hint requires either a bucket and advertise address or a file directory")),
            };
            let directory = hints.directory;
            let advertiser = Advertiser {
                cell: hints.cell,
                keeper,
                zone: self.zone.clone(),
                address,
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
                    if let Some(directory) = &directory {
                        let hint = advertiser.hint(&segments, now_ms);
                        let directory = directory.clone();
                        let cell = advertiser.cell.clone();
                        tokio::task::spawn_blocking(move || {
                            crate::stream::log::hints::publish_local(&directory, &cell, &hint)
                        }).await.map_err(io::Error::other)??;
                    } else if let Some(store) = &store {
                        let _ = advertiser.round(store, &segments, now_ms).await;
                    }
                    tokio::select! {
                        () = stop.cancelled() => return Ok::<_, io::Error>(()),
                        () = tokio::time::sleep(period) => {}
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
                    let Ok(acceptor) = reloading.acceptor() else {
                        continue;
                    };
                    let segments = Arc::clone(&segments);
                    let cell = cell.clone();
                    connections.spawn(async move {
                        let _ = serve_connection(socket, acceptor, &cell, segments).await;
                    });
                }
            }
        };
        connections.shutdown().await;
        background.shutdown().await;
        result
    }
}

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

/// Live segments and the witness clock, for the exporter.
fn render_metrics(segments: &SegmentStore) -> String {
    let mut out = String::new();
    metrics::gauge(&mut out, "logkeeper_up", "Whether the keeper answers.", 1);
    metrics::gauge(
        &mut out,
        "logkeeper_segments_live",
        "Live segments this keeper holds.",
        segments.live() as u64,
    );
    let ahead_us = segments.witness_ahead_us();
    metrics::gauge(
        &mut out,
        "logkeeper_witness_ahead_seconds",
        "How far the keeper's last signed witness time is ahead of its wall clock.",
        u64::try_from(ahead_us / 1_000_000).unwrap_or(0),
    );
    metrics::gauge(
        &mut out,
        "logkeeper_witness_stuck",
        "Whether the last signed witness time is more than MAX_WITNESS_STEP (10 min) \
         ahead of the wall clock.",
        u64::from(segments.witness_stuck()),
    );
    out
}

/// One authenticated connection: derive the caller once, refuse it unless
/// it is of this keeper's `cell`, then decide its segment requests
/// concurrently and answer them in order. Any other request closes the
/// connection.
async fn serve_connection(
    socket: TcpStream,
    acceptor: TlsAcceptor,
    cell: &CellId,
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
    let caller = caller.clone();
    match tokio::task::spawn_blocking(move || store.step(&caller, request)).await {
        Ok(Ok(reply)) => Ok(Reply::Segment {
            body: wire::encode_reply(&reply).into(),
        }),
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
        u64::try_from(crate::stream::log::store::wall_us() / 1000).unwrap()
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

    #[tokio::test]
    async fn live_keeper_hot_reloads_tls_and_signing_identity_when_files_change() {
        use crate::stream::log::keeper::{SegReply, SegRequest};
        use crate::stream::log::net::TransportPort;
        use crate::stream::log::port::KeeperPort;
        use logkeeper_contract::next::log::{
            CellId, DbId, DbRef, KeeperId as ContractKeeperId, LOG_FORMAT, Lsn, Member, NodeId,
            PoolId, Predecessor, SegmentGenesis,
        };

        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("keeper.pem");
        let key_path = dir.path().join("keeper.key");
        let ca_path = dir.path().join("ca.pem");
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let (issuer, ca_pem_str, roots) = ca_pem();
        let (cert1, key1) = cert_pem(&issuer, 10, PoolId::KEEPERS);
        std::fs::write(&ca_path, &ca_pem_str).unwrap();
        std::fs::write(&cert_path, &cert1).unwrap();
        std::fs::write(&key_path, &key1).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let cfg = Config {
            keeper: uuid::Uuid::from_u128(10),
            listen: addr,
            metrics_listen: None,
            data: data_dir,
            zone: "z1".into(),
            certificate: cert_path.clone(),
            private_key: key_path.clone(),
            ca: ca_path.clone(),
            sync_mode: SyncMode::Fsync,
            quiet_ms: 100,
            capacity: 128,
            segment_expiry_secs: 3600,
            hints: None,
            identity_reload_ms: 20,
        };
        let server = tokio::spawn(cfg.serve(listener, stop.clone()));

        let client_id = keeper(&issuer, &roots, 99, "p");
        let discovery = Arc::new(StaticDiscovery::new([(
            KeeperId(10),
            addr.to_string(),
        )]));
        let transport = connect(client_id.clone(), discovery);
        let port = TransportPort::new(transport);
        let verifier = client_id.identity_verifier();

        let make_genesis = |nonce: u128| SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c").unwrap(),
                pool: PoolId::new("p").unwrap(),
                db: DbId(1),
            },
            writer: client_id.key_digest(),
            writer_node: NodeId(99),
            segment_key: [3; 32],
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            members: vec![
                Member { keeper: ContractKeeperId(10), zone: "z1".into() },
                Member { keeper: ContractKeeperId(11), zone: "z2".into() },
                Member { keeper: ContractKeeperId(12), zone: "z3".into() },
            ],
            masking_base: Lsn(0),
            nonce,
        };

        // 1. Before rotation: create & fence segment 1; capture its signed chain.
        let g1 = make_genesis(1);
        let s1 = g1.id();
        assert!(matches!(
            port.call(ContractKeeperId(10), SegRequest::Genesis { genesis: g1 }).await,
            Ok(SegReply::Created)
        ));
        let Ok(SegReply::Fenced(state1)) =
            port.call(ContractKeeperId(10), SegRequest::Fence { segment: s1 }).await
        else {
            panic!("expected fenced reply before rotation");
        };
        let first_sig = state1.fence.expect("signed fence reply before rotation");
        assert!(first_sig.verifies(s1, &verifier));

        // 2. Rotate keeper cert & key on disk (brand-new keypair for the same keeper UUID).
        let (cert2, key2) = cert_pem(&issuer, 10, PoolId::KEEPERS);
        std::fs::write(&cert_path, &cert2).unwrap();
        std::fs::write(&key_path, &key2).unwrap();

        // Wait for the watcher to pick up the new cert and verify a fresh Fence reply uses it.
        let g2 = make_genesis(2);
        let s2 = g2.id();
        assert!(matches!(
            port.call(ContractKeeperId(10), SegRequest::Genesis { genesis: g2 }).await,
            Ok(SegReply::Created)
        ));
        let mut second_sig = None;
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let Ok(SegReply::Fenced(state2)) =
                port.call(ContractKeeperId(10), SegRequest::Fence { segment: s2 }).await
            else {
                continue;
            };
            if let Some(signed) = state2.fence
                && signed.signature.chain != first_sig.signature.chain
            {
                second_sig = Some(signed);
                break;
            }
        }
        let second_sig = second_sig.expect("keeper hot-reloaded its identity and signed with the new chain");
        assert!(second_sig.verifies(s2, &verifier));
        // The pre-rotation fence signature still verifies.
        assert!(first_sig.verifies(s1, &verifier));

        // 3. A brand-new mTLS client connects after rotation and succeeds against the reloaded acceptor.
        let fresh_client = connect(
            client_id.clone(),
            Arc::new(StaticDiscovery::new([(KeeperId(10), addr.to_string())])),
        );
        let fresh_port = TransportPort::new(fresh_client);
        assert!(matches!(
            fresh_port
                .call(ContractKeeperId(10), SegRequest::Query { segment: s2 })
                .await,
            Ok(SegReply::State(s)) if s.fenced
        ));
        // Also verify the reloaded TLS acceptor actually serves `cert2` on a fresh handshake.
        let connector = client_id.connector().unwrap();
        let tcp = TcpStream::connect(addr).await.unwrap();
        let name = ServerName::try_from("logkeeper").unwrap();
        let tls = connector.connect(name, tcp).await.unwrap();
        let presented = tls
            .get_ref()
            .1
            .peer_certificates()
            .unwrap()
            .iter()
            .map(|c| c.as_ref().to_vec())
            .collect::<Vec<_>>();
        assert_eq!(presented, second_sig.signature.chain);

        stop.cancel();
        server.await.unwrap().unwrap();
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

    #[tokio::test]
    async fn a_keeper_serves_its_cell_by_pool_and_refuses_other_cells() {
        use crate::stream::log::keeper::{SegRefusal, SegReply, SegRequest};
        use crate::stream::log::net::TransportPort;
        use crate::stream::log::port::KeeperPort;
        use logkeeper_contract::next::log::{
            DbId, DbRef, KeeperId as ContractKeeperId, LOG_FORMAT, Lsn, Member, NodeId,
            Predecessor, SegmentGenesis,
        };

        let dir = tempfile::tempdir().unwrap();
        let (issuer, ca_pem_str, roots) = ca_pem();
        let (cert, key) = cert_pem(&issuer, 10, PoolId::KEEPERS);
        let paths = ["keeper.pem", "keeper.key", "ca.pem"].map(|name| dir.path().join(name));
        for (path, body) in paths.iter().zip([&cert, &key, &ca_pem_str]) {
            std::fs::write(path, body).unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let [certificate, private_key, ca_path] = paths;
        let server = tokio::spawn(
            Config {
                keeper: uuid::Uuid::from_u128(10),
                listen: addr,
                metrics_listen: None,
                data: dir.path().join("data"),
                zone: "z1".into(),
                certificate,
                private_key,
                ca: ca_path,
                sync_mode: SyncMode::Fsync,
                quiet_ms: 100,
                capacity: 128,
                segment_expiry_secs: 3600,
                hints: None,
                identity_reload_ms: 1000,
            }
            .serve(listener, stop.clone()),
        );
        let port = |identity: &NodeIdentity| {
            TransportPort::new(connect(
                identity.clone(),
                Arc::new(StaticDiscovery::new([(KeeperId(10), addr.to_string())])),
            ))
        };
        let genesis = |writer: &NodeIdentity, pool: &str, nonce: u128| SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c").unwrap(),
                pool: PoolId::new(pool).unwrap(),
                db: DbId(1),
            },
            writer: writer.key_digest(),
            writer_node: NodeId(writer.node().0),
            segment_key: [3; 32],
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            members: (10..=12)
                .map(|k| Member {
                    keeper: ContractKeeperId(k),
                    zone: format!("z{}", k - 9),
                })
                .collect(),
            masking_base: Lsn(0),
            nonce,
        };
        let k10 = ContractKeeperId(10);

        // A node certificate with no role SAN: writer and reader in its cell.
        let writer = issue(&issuer, &roots, 20, "c", "p", &[]);
        let writer_port = port(&writer);
        let g = genesis(&writer, "p", 1);
        let segment = g.id();
        assert_eq!(
            writer_port.call(k10, SegRequest::Genesis { genesis: g }).await,
            Ok(SegReply::Created)
        );
        // A reader of the same cell and pool, also without a role SAN.
        let reader = issue(&issuer, &roots, 21, "c", "p", &[]);
        assert!(matches!(
            port(&reader).call(k10, SegRequest::Query { segment }).await,
            Ok(SegReply::State(_))
        ));
        // Same cell, another pool: the segment's pool decides.
        let stranger = issue(&issuer, &roots, 22, "c", "q", &[]);
        assert_eq!(
            port(&stranger).call(k10, SegRequest::Query { segment }).await,
            Ok(SegReply::Refused(SegRefusal::NotInScope))
        );
        // Another cell: refused before any request, even for its own pool.
        let foreign = issue(&issuer, &roots, 23, "d", "p", &[]);
        assert!(port(&foreign).call(k10, SegRequest::Query { segment }).await.is_err());
        // Another keeper (pool `keepers`) gets no data-plane standing, and
        // no database lives in a reserved pool.
        let peer = issue(&issuer, &roots, 11, "c", PoolId::KEEPERS, &[]);
        let peer_port = port(&peer);
        assert_eq!(
            peer_port.call(k10, SegRequest::Query { segment }).await,
            Ok(SegReply::Refused(SegRefusal::NotInScope))
        );
        for reserved in [PoolId::KEEPERS, PoolId::CONTROL] {
            assert_eq!(
                peer_port
                    .call(k10, SegRequest::Genesis { genesis: genesis(&peer, reserved, 2) })
                    .await,
                Ok(SegReply::Refused(SegRefusal::NotInScope))
            );
        }

        stop.cancel();
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_node_pool_certificate_neither_serves_nor_passes_as_a_keeper() {
        let dir = tempfile::tempdir().unwrap();
        let (issuer, ca_pem_str, roots) = ca_pem();
        // Even with a `role:keeper` SAN, pool `p` is not a keeper.
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::default();
        params.subject_alt_names = [
            format!("urn:logkeeper:node:{}", uuid::Uuid::from_u128(10)),
            "urn:logkeeper:cell:c".into(),
            "urn:logkeeper:pool:p".into(),
            "urn:logkeeper:role:keeper".into(),
        ]
        .into_iter()
        .map(|uri| SanType::URI(uri.try_into().unwrap()))
        .collect();
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        let certificate = params.signed_by(&key, &issuer).unwrap();
        let paths = ["node.pem", "node.key", "ca.pem"].map(|name| dir.path().join(name));
        for (path, body) in paths
            .iter()
            .zip([certificate.pem(), key.serialize_pem(), ca_pem_str])
        {
            std::fs::write(path, body).unwrap();
        }
        let [certificate, private_key, ca_path] = paths;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let refused = Config {
            keeper: uuid::Uuid::from_u128(10),
            listen: addr,
            metrics_listen: None,
            data: dir.path().join("data"),
            zone: "z1".into(),
            certificate,
            private_key,
            ca: ca_path,
            sync_mode: SyncMode::Fsync,
            quiet_ms: 100,
            capacity: 128,
            segment_expiry_secs: 3600,
            hints: None,
            identity_reload_ms: 1000,
        }
        .serve(listener, CancellationToken::new())
        .await;
        assert!(refused.is_err());
        // A client refuses a server answering with a node-pool certificate.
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

#[cfg(test)]
mod metrics_tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use logkeeper_contract::next::log::{CellId, KeeperId, PoolId};

    use super::*;
    use crate::stream::log::keeper::{Caller, SegReply, SegRequest};
    use crate::stream::log::store::{StoreSettings, WallClock};

    /// A keeper whose persisted last witness time is more than
    /// `MAX_WITNESS_STEP` ahead of its wall clock (its clock went back an
    /// hour across a restart) exports how far ahead and that it is stuck;
    /// once the clock catches up both clear.
    #[test]
    fn the_exporter_shows_a_last_witness_time_ahead_of_the_clock() {
        let dir = tempfile::tempdir().unwrap();
        let ids = Arc::new(logkeeper_contract::next::log::identity::TestIdentities::new());
        let cell = CellId::new("c1").unwrap();
        let mut settings = StoreSettings::new(KeeperId(1), "a", 1_000);
        settings.identity = Some(Arc::new(ids.issue(KeeperId(1))));
        settings.cell = Some(cell.clone());
        let signed = 1_800_000_000_000_000;
        let wall = Arc::new(AtomicI64::new(signed));
        let clock: WallClock = {
            let wall = Arc::clone(&wall);
            Arc::new(move || wall.load(Ordering::SeqCst))
        };
        let caller = Caller {
            key: [1; 32],
            node: logkeeper_contract::next::NodeId(1),
            scope: logkeeper_contract::next::Scope {
                cell: cell.clone(),
                pool: PoolId::new("control").unwrap(),
            },
        };
        let witness = |store: &SegmentStore| {
            let request = SegRequest::Witness {
                cell: cell.clone(),
                nonce: [3; 32],
            };
            match store.step(&caller, request).unwrap() {
                SegReply::Witnessed(answer) => answer.at_us,
                other => panic!("expected a witness, got {other:?}"),
            }
        };
        let line = |text: &str, name: &str| {
            text.lines()
                .find(|l| l.starts_with(&format!("{name} ")))
                .map(str::to_owned)
        };

        let store = SegmentStore::open_with_clock(dir.path(), settings.clone(), Arc::clone(&clock))
            .unwrap();
        assert_eq!(witness(&store), signed);
        let text = render_metrics(&store);
        assert_eq!(
            line(&text, "logkeeper_witness_ahead_seconds").unwrap(),
            "logkeeper_witness_ahead_seconds 0"
        );
        assert_eq!(
            line(&text, "logkeeper_witness_stuck").unwrap(),
            "logkeeper_witness_stuck 0"
        );
        drop(store);

        // The clock is an hour behind the persisted last signed time.
        wall.store(signed - 3_600_000_000, Ordering::SeqCst);
        let store = SegmentStore::open_with_clock(dir.path(), settings.clone(), Arc::clone(&clock))
            .unwrap();
        assert!(store.witness_stuck());
        assert_eq!(store.witness_ahead_us(), 3_600_000_000);
        let text = render_metrics(&store);
        assert_eq!(
            line(&text, "logkeeper_witness_ahead_seconds").unwrap(),
            "logkeeper_witness_ahead_seconds 3600"
        );
        assert_eq!(
            line(&text, "logkeeper_witness_stuck").unwrap(),
            "logkeeper_witness_stuck 1"
        );
        // It keeps signing that last time.
        assert_eq!(witness(&store), signed);
        assert!(store.witness_stuck());

        // Five minutes ahead is within the step: not stuck.
        wall.store(signed - 300_000_000, Ordering::SeqCst);
        let text = render_metrics(&store);
        assert_eq!(
            line(&text, "logkeeper_witness_ahead_seconds").unwrap(),
            "logkeeper_witness_ahead_seconds 300"
        );
        assert_eq!(
            line(&text, "logkeeper_witness_stuck").unwrap(),
            "logkeeper_witness_stuck 0"
        );
    }
}
