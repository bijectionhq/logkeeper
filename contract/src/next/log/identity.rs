//! A keeper's or node's CA-bound identity as a signer (`IDEAL.md` §0.3 item 2):
//! the key of its mTLS certificate, which names `{cell, pool, node}` and
//! nothing else (IDEAL L7). Keepers are the reserved pool `keepers`.
//!
//! - [`IdentitySigner::sign`] signs `(kind, bytes)` using [`SignKind`] and
//!   returns an [`IdentitySignature`]: the certificate chain (leaf first), the
//!   TLS 1.3 signature scheme and the signature.
//! - [`IdentityVerifier::verify_identity`] accepts a keeper signature only if
//!   the chain reaches the cell's trust anchors at `at_ms`, the leaf names
//!   `keeper` in the `keepers` pool, and the signature verifies under the leaf's
//!   key for `(kind, bytes)`.
//! - [`IdentityVerifier::verify_node`] is the same check for a node
//!   certificate of the database's `{cell, pool}` (`SignKind::Attestation`).

use std::io;

use super::{CellId, KeeperId, PoolId, SignKind, signed_bytes};

/// A signature by a keeper's or node's CA-bound identity key.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IdentitySignature {
    /// DER certificates, leaf first.
    pub chain: Vec<Vec<u8>>,
    /// The TLS 1.3 `SignatureScheme` code.
    pub scheme: u16,
    pub signature: Vec<u8>,
}

/// Most certificates a chain may carry.
const MAX_CHAIN: usize = 8;

impl IdentitySignature {
    /// Canonical bytes: u8 count of certificates (u32 length, DER each),
    /// scheme u16, signature (u16 length).
    pub fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::try_from(self.chain.len()).unwrap_or(0));
        for certificate in &self.chain {
            out.extend_from_slice(&u32::try_from(certificate.len()).unwrap_or(0).to_be_bytes());
            out.extend_from_slice(certificate);
        }
        out.extend_from_slice(&self.scheme.to_be_bytes());
        out.extend_from_slice(&u16::try_from(self.signature.len()).unwrap_or(0).to_be_bytes());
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

/// `kind.context() ‖ bytes`: what an identity signature covers.
pub fn signed_message(kind: SignKind, bytes: &[u8]) -> Vec<u8> {
    signed_bytes(kind, bytes)
}

/// A keeper's or node's CA-bound identity key, as a signer.
pub trait IdentitySigner: Send + Sync {
    /// The keeper or node UUID its certificate names.
    fn keeper(&self) -> KeeperId;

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
        node: KeeperId,
        cell: &CellId,
        pool: &PoolId,
        at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        let _ = (node, cell, pool, at_ms, kind, bytes, signature);
        false
    }
}

/// The TLS 1.3 code of Ed25519.
pub const ED25519: u16 = 0x0807;
