//! Record and identity types, and the IDEAL §0 log API ([`log`]).

use bytes::Bytes;
use std::fmt;

pub use crate::{BoxFuture, Lsn, MAX_APPEND_RECORDS};
pub use log::DbId;

pub mod log;

/// SHA-256 of a node certificate's SubjectPublicKeyInfo. The transport derives
/// it from the authenticated peer; no message carries it as proof.
pub type KeyDigest = [u8; 32];

/// A node's id: the UUID its certificate names in the
/// `urn:logkeeper:node:<uuid>` SAN. Keepers record the writer's node id as a
/// redirect hint that decides nothing.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u128);

/// Longest cell or pool name, in bytes.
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
/// (`{cell, pool, node}`), never what it may do: what a caller may do follows
/// from its key, cell and pool.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Caller {
    pub key: KeyDigest,
    /// The node id the certificate names (`urn:logkeeper:node:<uuid>`).
    pub node: NodeId,
    /// The cell and pool the certificate names.
    pub scope: Scope,
}

/// Where a forked database starts: the parent database id, the parent
/// position it was forked at, and the digest of the parent's top page
/// (catalog root) at that position. RTDB carries it inside its opaque Cold
/// root (`ForkRoot`); Logkeeper does not interpret it.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ForkBasis {
    pub parent: DbId,
    pub at: Lsn,
    /// The parent's top-page (catalog root) digest at `at`.
    pub image: [u8; 32],
    /// A system-time cap in microseconds (RTDB's `Timestamp(i64)`); `None`
    /// is uncapped. Logkeeper only carries it: any value is well formed,
    /// with any `at`, and storage enforces what it means.
    pub cap: Option<i64>,
}

impl ForkBasis {
    /// The only check anyone but the forking caller makes: a nonzero parent
    /// id and a position naming a record (`at ≥ 1`).
    pub fn well_formed(&self) -> bool {
        self.parent.0 != 0 && self.at.0 >= 1
    }
}

/// One record of an append. `masking` is one opaque bit the writer sets on
/// records that change answers at older cuts; Logkeeper never learns what it
/// means and reports the highest masking position in `Head` and `Query`.
///
/// A record as callers append and read it holds plaintext `bytes`. A record on
/// the log (at keepers, in a page's chain, in an inclusion proof) holds the
/// sealed bytes `masking u8 ‖ nonce ‖ ct ‖ tag`: the bit leads the sealed bytes,
/// so the plain leaf digest `SHA-256(sealed)` binds it, and it is in the AEAD
/// AAD as well. There `masking` must equal `bytes[0]` ([`Record::sealed`],
/// [`Record::masking_matches_sealed`]); keepers, readers and proof verifiers
/// refuse any sealed record where it does not.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Record {
    pub bytes: Bytes,
    pub masking: bool,
}

impl Record {
    /// A record without the masking bit.
    pub fn plain(bytes: impl Into<Bytes>) -> Self {
        Self {
            bytes: bytes.into(),
            masking: false,
        }
    }

    /// A record with the masking bit.
    pub fn masking(bytes: impl Into<Bytes>) -> Self {
        Self {
            bytes: bytes.into(),
            masking: true,
        }
    }

    /// A sealed record (`masking u8 ‖ nonce ‖ ct ‖ tag`) with its masking
    /// bit derived from the leading byte, or `None` if that byte is not `0`
    /// or `1` (or the bytes are empty).
    pub fn sealed(bytes: impl Into<Bytes>) -> Option<Self> {
        let bytes = bytes.into();
        let masking = crate::segment_keys::sealed_masking(&bytes)?;
        Some(Self { bytes, masking })
    }

    /// Whether this sealed record's `masking` equals its leading byte: the
    /// single source of the bit on the log, which the leaf digest binds.
    pub fn masking_matches_sealed(&self) -> bool {
        logkeeper_law::masking_bound(self.masking, self.bytes.first().copied())
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

impl AsRef<[u8]> for Record {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
