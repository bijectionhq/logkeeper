//! A node's certificate identity: its chain, private key and trust anchors
//! ([`NodeIdentity`]), and what a Logkeeper certificate names ([`Named`],
//! [`Caller`]). The TLS shell ([`crate::transport`]) builds its client and
//! server configurations from it, and the keeper wire ([`crate::kwire`])
//! renews it; this module depends on neither.

use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::Arc,
};

use logkeeper_contract::next::log::KeeperId;
use logkeeper_contract::next::{Caller, CellId, KeyDigest, NodeId, PoolId, Scope};
use sha2::{Digest as _, Sha256};
use tokio_rustls::rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

/// The trust anchors when `NodeIdentity::load` is given no CA: this
/// variable, else `ca.pem` beside the certificate.
pub const CA_ENV: &str = "LOGKEEPER_CA";

const URN: &str = "urn:logkeeper:";
const MAX_URI_BYTES: usize = 4096;

pub(crate) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(crate) fn display_error(error: impl fmt::Display) -> io::Error {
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

pub(crate) fn parse_node(value: &str) -> Result<KeeperId, CallerError> {
    let id = uuid::Uuid::parse_str(value).map_err(|_| CallerError::Invalid("node"))?;
    if id.is_nil() || id.to_string() != value {
        return Err(CallerError::Invalid("node"));
    }
    Ok(KeeperId(id.as_u128()))
}

/// This node's certificate chain, private key and trust anchors.
pub struct NodeIdentity {
    pub(crate) chain: Vec<CertificateDer<'static>>,
    pub(crate) key: PrivateKeyDer<'static>,
    pub(crate) roots: Arc<RootCertStore>,
    pub(crate) named: Named,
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
