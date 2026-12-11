//! Who speaks, and where a database lives: node and keeper ids, cells,
//! pools and scopes, the authenticated [`Caller`] of a keeper request, a
//! database's address ([`DbId`], [`DbRef`]), and a CA-bound identity as a
//! signer (`IDEAL.md` §0.3 item 2).
//!
//! A certificate's key names `{cell, domain, pool, node}` and nothing else
//! (IDEAL L7, amended by R88). Keepers are the reserved pool `keepers`; a
//! keeper or control certificate names no storage domain, and a data-pool
//! certificate must name exactly one.
//!
//! - [`IdentitySigner::sign`] signs `(kind, bytes)` using [`crate::SignKind`]
//!   and returns an [`IdentitySignature`]: the certificate chain (leaf
//!   first), the TLS 1.3 signature scheme and the signature.
//! - [`IdentityVerifier::verify_identity`] accepts a keeper signature only if
//!   the chain reaches the cell's trust anchors at `at_ms`, the leaf names
//!   `keeper` in the `keepers` pool, and the signature verifies under the leaf's
//!   key for `(kind, bytes)`.
//! - [`IdentityVerifier::verify_node`] is the same check for a node
//!   certificate of the database's `{cell, pool}` (`SignKind::Attestation`).

use std::fmt;
use std::io;

use crate::sign::SignKind;

/// SHA-256 of a node certificate's SubjectPublicKeyInfo. The transport derives
/// it from the authenticated peer; no message carries it as proof.
pub type KeyDigest = [u8; 32];

/// A node's id: the UUID its certificate names in the
/// `urn:logkeeper:node:<uuid>` SAN. Keepers record the writer's node id as a
/// redirect hint that decides nothing.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u128);

/// Longest cell, pool or zone name, in bytes.
pub const MAX_SCOPE_NAME: usize = 255;

fn valid_scope_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_SCOPE_NAME
}

macro_rules! scope_name {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
        #[cfg_attr(feature = "serde", serde(try_from = "String", into = "String"))]
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            /// A name of 1 to `MAX_SCOPE_NAME` bytes.
            pub fn new(name: impl Into<String>) -> Option<Self> {
                let name = name.into();
                valid_scope_name(&name).then_some(Self(name))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = String;

            fn try_from(name: String) -> std::result::Result<Self, String> {
                Self::new(name).ok_or_else(|| concat!("invalid ", stringify!($name)).to_owned())
            }
        }

        impl From<$name> for String {
            fn from(name: $name) -> String {
                name.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}

scope_name!(
    /// A cell's name, as written in node certificates.
    CellId
);

scope_name!(
    /// A pool's name within its cell, as written in node certificates.
    PoolId
);

scope_name!(
    /// A keeper placement zone.
    Zone
);

/// A storage domain: the pools that share one data bucket, key home
/// (`keys/<domain>/`) and KMS key. The same string as `keyhome::KeyHome::domain`
/// and RTDB's create-only `PoolDomain` binding, written in a data-pool node
/// certificate as `urn:logkeeper:domain:<domain>` by the cell CA's issuer
/// and in every segment genesis (R88). One path segment: 1 to
/// `MAX_SCOPE_NAME` bytes of ASCII letters, digits, `-`, `_` and `.`, never
/// `.` or `..`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "String", into = "String"))]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DomainId(String);

impl DomainId {
    /// A domain name that is one path segment, else `None`.
    pub fn new(name: impl Into<String>) -> Option<Self> {
        let name = name.into();
        let segment = valid_scope_name(&name)
            && name != "."
            && name != ".."
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
        segment.then_some(Self(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for DomainId {
    type Error = String;

    fn try_from(name: String) -> std::result::Result<Self, String> {
        Self::new(name).ok_or_else(|| "invalid DomainId".to_owned())
    }
}

impl From<DomainId> for String {
    fn from(domain: DomainId) -> String {
        domain.0
    }
}

impl fmt::Display for DomainId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl PoolId {
    /// The reserved pool of keepers: the only certificates that serve the
    /// segment wire and sign fence replies.
    pub const KEEPERS: &'static str = "keepers";
    /// The reserved pool of control-plane principals. Keepers grant it
    /// nothing: they have no admin surface.
    pub const CONTROL: &'static str = "control";

    /// Whether this is the reserved `keepers` pool.
    pub fn is_keepers(&self) -> bool {
        self.0 == Self::KEEPERS
    }

    /// Whether this pool is reserved (`keepers`, `control`) and so names no
    /// database: no segment lives in it.
    pub fn is_reserved(&self) -> bool {
        self.0 == Self::KEEPERS || self.0 == Self::CONTROL
    }
}

/// An isolation scope: the cell and pool a certificate names.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scope {
    pub cell: CellId,
    pub pool: PoolId,
}

/// Fixed-width caller identity supplied by the transport: the SHA-256 of the
/// authenticated peer certificate's SubjectPublicKeyInfo.
pub type IdentityId = KeyDigest;

/// The authenticated peer of one keeper request, as the transport derives it
/// from its mTLS session. A certificate names who is speaking
/// (`{cell, domain, pool, node}`), never what it may do: what a caller may do
/// follows from its key, cell, domain and pool.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Caller {
    pub key: KeyDigest,
    /// The node id the certificate names (`urn:logkeeper:node:<uuid>`).
    pub node: NodeId,
    /// The cell and pool the certificate names.
    pub scope: Scope,
    /// The storage domain the certificate names
    /// (`urn:logkeeper:domain:<domain>`, R88): `Some` for a data-pool node,
    /// `None` for a reserved pool (`keepers`, `control`). The transport
    /// refuses a data-pool certificate without one.
    pub domain: Option<DomainId>,
}

impl Caller {
    /// Whether this caller's certificate names `domain`. A caller without a
    /// domain (a reserved pool) is in no domain.
    pub fn in_domain(&self, domain: &DomainId) -> bool {
        self.domain.as_ref() == Some(domain)
    }
}

/// A database's id: opaque, 128 bits, never reused.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DbId(pub u128);

/// Where a database's head lives: its cell, its pool, and its id. The pool
/// is the head's IAM prefix and the scope of every segment of the database.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DbRef {
    pub cell: CellId,
    pub pool: PoolId,
    pub db: DbId,
}

impl DbRef {
    /// Whether `self` and `other` name the same database: the same cell and
    /// database id. The pool is placement, not identity (database ids are
    /// unique per cell and never reused, and the head register's location
    /// fixes the pool), so a checkpoint taken in one pool is a valid basis
    /// for the same database adopted into another (a pool move).
    pub fn same_database(&self, other: &DbRef) -> bool {
        self.cell == other.cell && self.db == other.db
    }
}

/// A keeper's id (the UUID of its certificate).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeeperId(pub u128);

/// One member of a segment, with the zone its certificate names. A member
/// signs its fence replies ([`SignedFenced`]) with its CA-bound identity
/// key (`SignKind::Fenced`), so the genesis names no key.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Member {
    pub keeper: KeeperId,
    pub zone: Zone,
}

/// A signature by a keeper's or node's CA-bound identity key.
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "IdentitySignatureFields")
)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IdentitySignature {
    /// DER certificates, leaf first.
    chain: Vec<Vec<u8>>,
    /// The TLS 1.3 `SignatureScheme` code.
    pub scheme: u16,
    signature: Vec<u8>,
}

/// Most certificates a chain may carry.
const MAX_CHAIN: usize = 8;

#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct IdentitySignatureFields {
    chain: Vec<Vec<u8>>,
    scheme: u16,
    signature: Vec<u8>,
}

#[cfg(feature = "serde")]
impl TryFrom<IdentitySignatureFields> for IdentitySignature {
    type Error = io::Error;

    fn try_from(value: IdentitySignatureFields) -> Result<Self, Self::Error> {
        Self::new(value.chain, value.scheme, value.signature)
    }
}

impl IdentitySignature {
    pub fn new(chain: Vec<Vec<u8>>, scheme: u16, signature: Vec<u8>) -> io::Result<Self> {
        if chain.len() > MAX_CHAIN
            || chain.iter().any(|cert| u32::try_from(cert.len()).is_err())
            || u16::try_from(signature.len()).is_err()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "identity signature exceeds wire bounds",
            ));
        }
        Ok(Self {
            chain,
            scheme,
            signature,
        })
    }

    pub fn chain(&self) -> &[Vec<u8>] {
        &self.chain
    }

    pub fn signature(&self) -> &[u8] {
        &self.signature
    }

    /// Canonical bytes: u8 count of certificates (u32 length, DER each),
    /// scheme u16, signature (u16 length).
    pub fn put(&self, out: &mut Vec<u8>) {
        out.push(self.chain.len() as u8);
        for certificate in &self.chain {
            out.extend_from_slice(&(certificate.len() as u32).to_be_bytes());
            out.extend_from_slice(certificate);
        }
        out.extend_from_slice(&self.scheme.to_be_bytes());
        out.extend_from_slice(&(self.signature.len() as u16).to_be_bytes());
        out.extend_from_slice(&self.signature);
    }

    /// Reads one from the front of `bytes`, returning the rest.
    pub fn take(bytes: &[u8]) -> Option<(Self, &[u8])> {
        let (&count, mut rest) = bytes.split_first()?;
        if usize::from(count) > MAX_CHAIN {
            return None;
        }
        let mut chain = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let (len, tail) = rest.split_at_checked(4)?;
            let len = u32::from_be_bytes(len.try_into().ok()?) as usize;
            let (certificate, tail) = tail.split_at_checked(len)?;
            chain.push(certificate.to_vec());
            rest = tail;
        }
        let (scheme, rest) = rest.split_at_checked(2)?;
        let (len, rest) = rest.split_at_checked(2)?;
        let len = usize::from(u16::from_be_bytes(len.try_into().ok()?));
        let (signature, rest) = rest.split_at_checked(len)?;
        Some((
            Self {
                chain,
                scheme: u16::from_be_bytes(scheme.try_into().ok()?),
                signature: signature.to_vec(),
            },
            rest,
        ))
    }
}

/// A keeper's or node's CA-bound identity key, as a signer.
pub trait IdentitySigner: Send + Sync {
    /// The keeper or node UUID its certificate names.
    fn node(&self) -> NodeId;

    /// Signs `(kind, bytes)` under `kind.context()`.
    fn sign(&self, kind: SignKind, bytes: &[u8]) -> io::Result<IdentitySignature>;
}

/// Checks keeper and node CA-identity signatures against the cell's trust anchors.
pub trait IdentityVerifier: Send + Sync {
    /// Whether `signature` is `keeper`'s over `(kind, bytes)`: the chain
    /// reaches the trust anchors at `at_ms`, the leaf names `keeper` in the
    /// `keepers` pool, and the signature verifies under it.
    fn verify_identity(
        &self,
        keeper: KeeperId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool;

    /// Whether `signature` is `node`'s over `(kind, bytes)`: the chain reaches
    /// the trust anchors at `at_ms`, the leaf names `node` in `{cell, pool}`,
    /// and the signature verifies under it.
    #[allow(clippy::too_many_arguments)]
    fn verify_node(
        &self,
        node: NodeId,
        cell: &CellId,
        pool: &PoolId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool;
}

/// The TLS 1.3 code of Ed25519.
pub const ED25519: u16 = 0x0807;
