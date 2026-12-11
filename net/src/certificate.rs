//! A node's certificate identity: its chain, private key and trust anchors
//! ([`NodeIdentity`]), and what a Logkeeper certificate names ([`Named`],
//! [`Caller`]). The TLS shell ([`crate::transport`]) builds its client and
//! server configurations from it, and the keeper wire ([`crate::kwire`])
//! renews it; this module depends on neither.

use std::{fmt, io, sync::Arc};

use logkeeper_contract::{Caller, CellId, DomainId, KeyDigest, NodeId, PoolId, Scope};
use sha2::{Digest as _, Sha256};
use tokio_rustls::rustls::{
    RootCertStore,
    pki_types::{CertificateDer, PrivateKeyDer},
};
use x509_parser::{extensions::GeneralName, parse_x509_certificate};

use crate::lifetime::Validity;

/// The trust anchors when `NodeIdentity::load` is given no CA: this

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
    pub node: NodeId,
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
    let mut domain = None;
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
            "domain" => set(
                &mut domain,
                "domain",
                DomainId::new(value).ok_or(CallerError::Invalid("domain"))?,
            )?,
            _ => return Err(CallerError::Invalid("kind")),
        }
    }
    let node = node.ok_or(CallerError::Missing("node"))?;
    let scope = Scope {
        cell: cell.ok_or(CallerError::Missing("cell"))?,
        pool: pool.ok_or(CallerError::Missing("pool"))?,
    };
    // R88: a data-pool certificate names exactly one storage domain; a
    // reserved pool's (`keepers`, `control`) names none.
    match (scope.pool.is_reserved(), &domain) {
        (false, None) => return Err(CallerError::Missing("domain")),
        (true, Some(_)) => return Err(CallerError::Invalid("domain")),
        _ => {}
    }
    Ok(Named {
        node,
        caller: Caller { key, scope, node, domain },
    })
}

fn set<T>(slot: &mut Option<T>, kind: &'static str, value: T) -> Result<(), CallerError> {
    if slot.replace(value).is_some() {
        return Err(CallerError::Duplicate(kind));
    }
    Ok(())
}

pub(crate) fn parse_node(value: &str) -> Result<NodeId, CallerError> {
    let id = uuid::Uuid::parse_str(value).map_err(|_| CallerError::Invalid("node"))?;
    if id.is_nil() || id.to_string() != value {
        return Err(CallerError::Invalid("node"));
    }
    Ok(NodeId(id.as_u128()))
}

/// The validity window of a certificate, at whole seconds.
pub(crate) fn validity(certificate: &CertificateDer<'_>) -> io::Result<Validity> {
    let (_, certificate) = parse_x509_certificate(certificate.as_ref()).map_err(display_error)?;
    let window = certificate.validity();
    let ms = |seconds: i64| u64::try_from(seconds).unwrap_or(0).saturating_mul(1000);
    Ok(Validity {
        not_before_ms: ms(window.not_before.timestamp()),
        not_after_ms: ms(window.not_after.timestamp()),
    })
}

/// This node's certificate chain, private key and trust anchors.
pub struct NodeIdentity {
    pub(crate) chain: Vec<CertificateDer<'static>>,
    pub(crate) key: PrivateKeyDer<'static>,
    pub(crate) roots: Arc<RootCertStore>,
    pub(crate) named: Named,
    /// The leaf's validity window.
    pub(crate) validity: Validity,
}
