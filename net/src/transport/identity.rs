//! TLS configuration, signing, and reload for a node's certificate identity.
//!
//! A configuration presents its leaf through a [`LeafResolver`], which
//! checks the leaf's validity at every handshake. [`ReloadingIdentity`]
//! installs a renewed leaf into the same resolver, so the next handshake
//! presents it while established connections carry on (SPEC §7.2, §7.3).
//! An acceptor carries the trust anchors its client verifier uses, so the
//! keeper knows how long each peer it accepts stays authenticated (§7.4).

use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use logkeeper_contract::{
    Caller, IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId, KeyDigest, Scope,
    SignKind, signed_message,
};
use logkeeper_proto::kwire::ALPN;
use parking_lot::RwLock;
use sha2::{Digest as _, Sha256};
use tokio_rustls::{
    TlsAcceptor, TlsConnector,
    rustls::{
        self, ClientConfig, RootCertStore, ServerConfig, SignatureScheme,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
        server::WebPkiClientVerifier,
        sign::CertifiedKey,
        version::TLS13,
    },
};
use x509_parser::parse_x509_certificate;

use super::{
    provider,
    resolver::{Leaf, LeafResolver},
    serve::KeeperAcceptor,
    verify::{CaIdentityVerifier, KeeperVerifier},
};
use crate::certificate::{CA_ENV, NodeIdentity, display_error, invalid, named, validity};
use crate::lifetime::{Validity, wall_ms};

impl Clone for NodeIdentity {
    fn clone(&self) -> Self {
        Self {
            chain: self.chain.clone(),
            key: self.key.clone_key(),
            roots: Arc::clone(&self.roots),
            named: self.named.clone(),
            validity: self.validity,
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
        let validity = validity(leaf)?;
        Ok(Self {
            chain,
            key,
            roots: Arc::new(roots),
            named,
            validity,
        })
    }

    /// The certificate's validity window (SPEC §7.3).
    pub fn validity(&self) -> Validity {
        self.validity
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

    /// Whether the certificate is in the reserved `keepers` pool: only such
    /// an identity serves the keeper wire.
    pub fn is_keeper(&self) -> bool {
        self.named.is_keeper()
    }

    /// The SubjectPublicKeyInfo key bytes, which history keys must differ from.
    pub fn public_key(&self) -> io::Result<Vec<u8>> {
        let (_, certificate) =
            parse_x509_certificate(self.chain[0].as_ref()).map_err(display_error)?;
        Ok(certificate.public_key().subject_public_key.data.to_vec())
    }
}

impl NodeIdentity {
    /// The chain and its signing key, checked to match, as a resolver presents
    /// them.
    pub(crate) fn leaf(&self) -> io::Result<Leaf> {
        let key = CertifiedKey::from_der(self.chain.clone(), self.key.clone_key(), &provider())
            .map_err(display_error)?;
        Ok(Leaf {
            key: Arc::new(key),
            validity: self.validity,
        })
    }

    /// The TLS 1.3 client configuration this identity dials keepers with:
    /// its chain as the client certificate while it is valid, and only
    /// `keepers`-pool server certificates under its trust anchors accepted.
    pub fn connector(&self) -> io::Result<TlsConnector> {
        self.connector_with(Arc::new(LeafResolver::new(self.leaf()?)))
    }

    fn connector_with(&self, leaf: Arc<LeafResolver>) -> io::Result<TlsConnector> {
        let provider = provider();
        let verifier = Arc::new(KeeperVerifier {
            roots: Arc::clone(&self.roots),
            algorithms: provider.signature_verification_algorithms,
        });
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])
            .map_err(display_error)?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_cert_resolver(leaf);
        config.alpn_protocols = vec![ALPN.to_vec()];
        config.enable_sni = false;
        config.resumption = rustls::client::Resumption::disabled();
        Ok(TlsConnector::from(Arc::new(config)))
    }

    /// The TLS 1.3 server configuration a keeper serves with: refused
    /// unless this identity is in the `keepers` pool; every client must
    /// present a certificate under the trust anchors. A handshake while the
    /// certificate is outside its validity window is aborted. A connection
    /// it accepts ends when its peer's certificate path does (§7.4).
    pub fn acceptor(&self) -> io::Result<KeeperAcceptor> {
        self.acceptor_with(Arc::new(LeafResolver::new(self.leaf()?)))
    }

    pub(crate) fn acceptor_with(&self, leaf: Arc<LeafResolver>) -> io::Result<KeeperAcceptor> {
        if !self.named.is_keeper() {
            return Err(invalid("a keeper serves with a `keepers`-pool certificate"));
        }
        let provider = provider();
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::clone(&self.roots), Arc::clone(&provider))
                .build()
                .map_err(display_error)?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])
            .map_err(display_error)?
            .with_client_cert_verifier(verifier)
            .with_cert_resolver(leaf);
        config.alpn_protocols = vec![ALPN.to_vec()];
        config.send_tls13_tickets = 0;
        Ok(KeeperAcceptor {
            tls: TlsAcceptor::from(Arc::new(config)),
            roots: Arc::clone(&self.roots),
        })
    }
}

impl IdentitySigner for NodeIdentity {
    fn keeper(&self) -> logkeeper_contract::KeeperId {
        logkeeper_contract::KeeperId(self.named.node.0)
    }

    /// Signs `kind.context() ‖ bytes` with the certificate's private key, under
    /// the first TLS 1.3 scheme the key supports.
    fn sign(
        &self,
        kind: SignKind,
        bytes: &[u8],
    ) -> io::Result<IdentitySignature> {
        let key = provider()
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

/// Hot-reloading wrapper around a node or keeper [`NodeIdentity`] (`IDEAL.md` §0.3 item 2,
/// SPEC §7.2–§7.3).
///
/// Re-reads the PEM certificate, private key, and CA bundle whenever their bytes
/// change on disk, and installs a renewal for the next handshake: a keeper's
/// acceptor presents its leaf through one certificate resolver for the life of the
/// process, so connections already established are untouched. It refuses any
/// reload that fails to parse or to build its TLS configuration, changes
/// `(node, scope)` or the key, ends earlier than the current certificate, or is
/// not valid now, keeping the last valid identity active.
///
/// A renewal re-issues the certificate for the same key: the key is the
/// identity a genesis names its writer by (`Caller.key`), and a transport
/// renews in place only over the same key (`Transport::renew`). A new key is a
/// new identity, which a process takes only at its start.
///
/// It never signs while its certificate is outside its validity window: a
/// signature it could not stand behind fails rather than verifies nowhere.
pub struct ReloadingIdentity {
    cert: PathBuf,
    key: PathBuf,
    ca: PathBuf,
    expected_node: KeeperId,
    expected_scope: Scope,
    expected_key: KeyDigest,
    leaf: Arc<LeafResolver>,
    current: RwLock<IdentitySnapshot>,
}

struct IdentitySnapshot {
    identity: NodeIdentity,
    acceptor: Option<KeeperAcceptor>,
    fingerprint: [u8; 32],
    ca: [u8; 32],
    revision: u64,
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
    /// Load and validate the initial identity from disk. A certificate
    /// outside its validity window loads, and is neither presented nor
    /// signed with until a renewal replaces it.
    pub fn load(cert: PathBuf, key: PathBuf, ca: PathBuf) -> io::Result<Self> {
        let cert_bytes = std::fs::read(&cert)?;
        let key_bytes = std::fs::read(&key)?;
        let ca_bytes = std::fs::read(&ca)?;
        let identity = NodeIdentity::from_pem_bytes(&cert_bytes, &key_bytes, &ca_bytes)?;
        let leaf = Arc::new(LeafResolver::new(identity.leaf()?));
        let acceptor = if identity.named.is_keeper() {
            Some(identity.acceptor_with(Arc::clone(&leaf))?)
        } else {
            let _ = identity.connector()?;
            None
        };
        let expected_node = identity.node();
        let expected_scope = identity.caller().scope.clone();
        let expected_key = identity.key_digest();
        let fingerprint = pem_fingerprint(&cert_bytes, &key_bytes, &ca_bytes);
        Ok(Self {
            cert,
            key,
            ca,
            expected_node,
            expected_scope,
            expected_key,
            leaf,
            current: RwLock::new(IdentitySnapshot {
                identity,
                acceptor,
                fingerprint,
                ca: Sha256::digest(&ca_bytes).into(),
                revision: 0,
            }),
        })
    }

    /// Snapshot of the currently active identity.
    pub fn current(&self) -> NodeIdentity {
        self.current.read().identity.clone()
    }

    /// Snapshot of the certificate and its in-process reload revision.
    pub fn current_with_revision(&self) -> (NodeIdentity, u64) {
        let current = self.current.read();
        (current.identity.clone(), current.revision)
    }

    /// The active certificate's validity window (SPEC §7.3).
    pub fn validity(&self) -> Validity {
        self.current.read().identity.validity
    }

    /// The TLS acceptor (`keepers` pool only). It presents the newest
    /// installed certificate at each handshake, and aborts the handshake while
    /// that certificate is outside its validity window. It carries the
    /// trust anchors it verifies peers under: a change of anchors builds a
    /// new acceptor.
    pub fn acceptor(&self) -> io::Result<KeeperAcceptor> {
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
        let (unchanged, current_validity, current_ca) = {
            let current = self.current.read();
            (current.fingerprint == fingerprint, current.identity.validity, current.ca)
        };
        if unchanged {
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
        if identity.key_digest() != self.expected_key {
            return Err(invalid(
                "a renewal re-issues the certificate for the same key; a new key is a new identity",
            ));
        }
        if identity.validity.not_after_ms < current_validity.not_after_ms {
            return Err(invalid("a renewal never ends before the current certificate"));
        }
        if !identity.validity.contains(wall_ms()) {
            return Err(invalid("the renewed certificate is not valid now"));
        }
        let leaf = identity.leaf()?;
        let ca: [u8; 32] = Sha256::digest(&ca_bytes).into();
        let acceptor = if !self.expected_scope.pool.is_keepers() {
            let _ = identity.connector()?;
            None
        } else if ca == current_ca {
            // Same trust anchors: the installed acceptor presents the new leaf.
            self.current.read().acceptor.clone()
        } else {
            Some(identity.acceptor_with(Arc::clone(&self.leaf))?)
        };
        let mut current = self.current.write();
        self.leaf.install(leaf);
        let revision = current.revision.wrapping_add(1);
        *current = IdentitySnapshot { identity, acceptor, fingerprint, ca, revision };
        Ok(true)
    }
}

impl IdentitySigner for ReloadingIdentity {
    fn keeper(&self) -> logkeeper_contract::KeeperId {
        logkeeper_contract::KeeperId(self.expected_node.0)
    }

    /// Refused while the certificate is outside its validity window.
    fn sign(
        &self,
        kind: SignKind,
        bytes: &[u8],
    ) -> io::Result<IdentitySignature> {
        let current = self.current.read();
        if !current.identity.validity.contains(wall_ms()) {
            return Err(invalid("the identity's certificate is not valid now"));
        }
        current.identity.sign(kind, bytes)
    }
}

impl IdentityVerifier for ReloadingIdentity {
    fn verify_identity(
        &self,
        keeper: logkeeper_contract::KeeperId,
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
        node: logkeeper_contract::KeeperId,
        cell: &logkeeper_contract::CellId,
        pool: &logkeeper_contract::PoolId,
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
