//! A keeper's CA-bound identity as a signer of the objects it publishes
//! (SPEC r4 §2.9): the key of its mTLS certificate, whose
//! `urn:logkeeper:node` names the keeper and whose `role` is `keeper`.
//!
//! - [`IdentitySigner`] signs `context ‖ message` and returns an
//!   [`IdentitySignature`]: the certificate chain (leaf first), the TLS 1.3
//!   signature scheme and the signature. The keeper's `NodeIdentity`
//!   (`transport`) implements it.
//! - [`IdentityVerifier::verify_identity`] accepts a signature only if the
//!   chain reaches the cell's trust anchors (at the signing time), the leaf
//!   names `keeper` with the keeper role, and the signature verifies under
//!   the leaf's key. Logkeeper's `transport::CaIdentityVerifier` implements
//!   it.
//! - [`IdentityVerifier::verify_node`] is the same check for a node-role
//!   certificate scoped to a database's `{cell, pool}`: an in-scope node
//!   attesting a floor (Logkeeper's `keeper::FloorProof`).
//!
//! It lives in the contract because fence certificates (SPEC r4 §7.1 step
//! 6) are signed with it, and every reader of a certificate (the reference
//! log, history-proof verifiers) checks them. Logkeeper re-exports it as
//! `stream::log::identity`.
//!
//! Every use takes a distinct context string ending in a NUL, so a
//! signature over one kind of object never verifies as another.
//! [`TestIdentities`] is an Ed25519 stand-in for tests.

use std::collections::HashMap;
use std::io;
use std::sync::Mutex;

use super::{CellId, KeeperId, PoolId, Signer, verify_signature};

/// A signature by a keeper's CA-bound identity key.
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

/// `context ‖ message`: what an identity signature covers.
pub fn signed_message(context: &[u8], message: &[u8]) -> Vec<u8> {
    let mut out = context.to_vec();
    out.extend_from_slice(message);
    out
}

/// A keeper's identity key, as a signer.
pub trait IdentitySigner: Send + Sync {
    /// The keeper its certificate names.
    fn keeper(&self) -> KeeperId;

    /// Signs `context ‖ message`.
    fn sign_identity(&self, context: &[u8], message: &[u8]) -> io::Result<IdentitySignature>;
}

/// Checks keeper identity signatures against the cell's trust anchors.
pub trait IdentityVerifier: Send + Sync {
    /// Whether `signature` is `keeper`'s over `context ‖ message`: the
    /// chain reaches the trust anchors at `at_ms` (ms since the Unix
    /// epoch, the signing time the signed message carries), the leaf names
    /// `keeper` with the keeper role, and the signature verifies under it.
    fn verify_identity(
        &self,
        keeper: KeeperId,
        at_ms: u64,
        context: &[u8],
        message: &[u8],
        signature: &IdentitySignature,
    ) -> bool;

    /// Whether `signature` is node `node`'s over `context ‖ message`: the
    /// chain reaches the trust anchors at `at_ms`, the leaf names `node`
    /// with the node role, scoped to `{cell, pool}`, and the signature
    /// verifies under it. The default trusts no node.
    #[allow(clippy::too_many_arguments)]
    fn verify_node(
        &self,
        node: KeeperId,
        cell: &CellId,
        pool: &PoolId,
        at_ms: u64,
        context: &[u8],
        message: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        let _ = (node, cell, pool, at_ms, context, message, signature);
        false
    }
}

/// The TLS 1.3 code of Ed25519.
pub const ED25519: u16 = 0x0807;

const TEST_CERT: &[u8] = b"logkeeper/test-identity/v1\0";

/// Test identities: each keeper's "certificate" is a tag, its id and an
/// Ed25519 public key; the verifier trusts every key it issued (a renewed
/// identity's old key included, as a CA-issued certificate stays valid for
/// signatures made while it was).
#[derive(Default)]
pub struct TestIdentities {
    trusted: Mutex<HashMap<KeeperId, Vec<[u8; 32]>>>,
    /// Node identities: the key and the `{cell, pool}` each is scoped to.
    nodes: Mutex<HashMap<KeeperId, NodeScope>>,
}

/// A test node identity's key and the `{cell, pool}` it is scoped to.
type NodeScope = ([u8; 32], CellId, PoolId);

/// A keeper's test identity, from [`TestIdentities::issue`].
pub struct TestIdentity {
    keeper: KeeperId,
    signer: Signer,
}

impl TestIdentities {
    pub fn new() -> Self {
        Self::default()
    }

    /// A trusted identity for `keeper`, derived from its id.
    pub fn issue(&self, keeper: KeeperId) -> TestIdentity {
        self.renew(keeper, 0)
    }

    /// A trusted identity for `keeper` under a new key (from `seed`): a
    /// certificate renewal. Keys issued before stay trusted.
    pub fn renew(&self, keeper: KeeperId, seed: u8) -> TestIdentity {
        let identity = Self::untrusted(keeper, seed);
        let key = identity.signer.public_key();
        let mut trusted = self.trusted.lock().unwrap_or_else(|e| e.into_inner());
        let keys = trusted.entry(keeper).or_default();
        if !keys.contains(&key) {
            keys.push(key);
        }
        identity
    }

    /// A trusted node-role identity for `node` in `{cell, pool}` (from a
    /// seed distinct from any keeper's).
    pub fn issue_node(&self, node: KeeperId, cell: CellId, pool: PoolId) -> TestIdentity {
        let identity = Self::untrusted(node, 0x4e);
        self.nodes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(node, (identity.signer.public_key(), cell, pool));
        identity
    }

    /// An identity naming `keeper` that this verifier did not issue (a
    /// forger's), from `seed`.
    pub fn untrusted(keeper: KeeperId, seed: u8) -> TestIdentity {
        let mut bytes = [seed; 32];
        bytes[..16].copy_from_slice(&keeper.0.to_be_bytes());
        TestIdentity {
            keeper,
            signer: Signer::from_seed(&bytes),
        }
    }
}

impl TestIdentity {
    /// The same key, claiming another keeper's name (a forger's).
    pub fn claiming(self, keeper: KeeperId) -> Self {
        Self {
            keeper,
            signer: self.signer,
        }
    }
}

impl IdentitySigner for TestIdentity {
    fn keeper(&self) -> KeeperId {
        self.keeper
    }

    fn sign_identity(&self, context: &[u8], message: &[u8]) -> io::Result<IdentitySignature> {
        let mut certificate = TEST_CERT.to_vec();
        certificate.extend_from_slice(&self.keeper.0.to_be_bytes());
        certificate.extend_from_slice(&self.signer.public_key());
        Ok(IdentitySignature {
            chain: vec![certificate],
            scheme: ED25519,
            signature: self
                .signer
                .sign(&signed_message(context, message))
                .to_vec(),
        })
    }
}

/// The id and key a test certificate names, if `signature` verifies
/// under that key over `context ‖ message`.
fn test_signed(
    context: &[u8],
    message: &[u8],
    signature: &IdentitySignature,
) -> Option<(KeeperId, [u8; 32])> {
    let rest = signature.chain.first()?.strip_prefix(TEST_CERT)?;
    let (named, key) = rest.split_at(16.min(rest.len()));
    let named = <[u8; 16]>::try_from(named).ok()?;
    let key = <[u8; 32]>::try_from(key).ok()?;
    let sig = <[u8; 64]>::try_from(signature.signature.as_slice()).ok()?;
    (signature.scheme == ED25519 && verify_signature(&key, &signed_message(context, message), &sig))
        .then_some((KeeperId(u128::from_be_bytes(named)), key))
}

impl IdentityVerifier for TestIdentities {
    fn verify_node(
        &self,
        node: KeeperId,
        cell: &CellId,
        pool: &PoolId,
        _at_ms: u64,
        context: &[u8],
        message: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        test_signed(context, message, signature).is_some_and(|(named, key)| {
            named == node
                && self
                    .nodes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&node)
                    .is_some_and(|(k, c, p)| *k == key && c == cell && p == pool)
        })
    }

    fn verify_identity(
        &self,
        keeper: KeeperId,
        _at_ms: u64,
        context: &[u8],
        message: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        let Some(leaf) = signature.chain.first() else {
            return false;
        };
        let Some(rest) = leaf.strip_prefix(TEST_CERT) else {
            return false;
        };
        let (named, key) = rest.split_at(16.min(rest.len()));
        let (Ok(named), Ok(key), Ok(sig)) = (
            <[u8; 16]>::try_from(named),
            <[u8; 32]>::try_from(key),
            <[u8; 64]>::try_from(signature.signature.as_slice()),
        ) else {
            return false;
        };
        signature.scheme == ED25519
            && KeeperId(u128::from_be_bytes(named)) == keeper
            && self
                .trusted
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&keeper)
                .is_some_and(|keys| keys.contains(&key))
            && verify_signature(&key, &signed_message(context, message), &sig)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_identities_verify_only_what_they_issued_for_the_named_keeper() {
        let identities = TestIdentities::new();
        let one = identities.issue(KeeperId(1));
        identities.issue(KeeperId(2));
        let signature = one.sign_identity(b"ctx\0", b"m").unwrap();
        let (again, rest) = {
            let mut out = Vec::new();
            signature.put(&mut out);
            let (again, rest) = IdentitySignature::take(&out).unwrap();
            (again, rest.len())
        };
        assert_eq!((again.clone(), rest), (signature.clone(), 0));
        assert!(identities.verify_identity(KeeperId(1), 0, b"ctx\0", b"m", &signature));
        assert!(!identities.verify_identity(KeeperId(1), 0, b"other\0", b"m", &signature));
        assert!(!identities.verify_identity(KeeperId(2), 0, b"ctx\0", b"m", &signature));
        let forged = TestIdentities::untrusted(KeeperId(2), 9)
            .sign_identity(b"ctx\0", b"m")
            .unwrap();
        assert!(!identities.verify_identity(KeeperId(2), 0, b"ctx\0", b"m", &forged));
        let claimed = identities
            .issue(KeeperId(3))
            .claiming(KeeperId(2))
            .sign_identity(b"ctx\0", b"m")
            .unwrap();
        assert!(!identities.verify_identity(KeeperId(2), 0, b"ctx\0", b"m", &claimed));
        // A node identity verifies only as that node, in its scope.
        let (cell, pool) = (CellId::new("c").unwrap(), PoolId::new("p").unwrap());
        let node = identities
            .issue_node(KeeperId(9), cell.clone(), pool.clone())
            .sign_identity(b"ctx\0", b"m")
            .unwrap();
        assert!(identities.verify_node(KeeperId(9), &cell, &pool, 0, b"ctx\0", b"m", &node));
        let other = PoolId::new("q").unwrap();
        assert!(!identities.verify_node(KeeperId(9), &cell, &other, 0, b"ctx\0", b"m", &node));
        assert!(!identities.verify_identity(KeeperId(9), 0, b"ctx\0", b"m", &node));
        let keeper = identities.issue(KeeperId(1)).sign_identity(b"ctx\0", b"m").unwrap();
        assert!(!identities.verify_node(KeeperId(1), &cell, &pool, 0, b"ctx\0", b"m", &keeper));
    }
}
