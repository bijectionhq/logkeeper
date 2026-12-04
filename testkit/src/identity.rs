//! Test identities: stand-ins for CA-bound keeper and node keys. Each
//! "certificate" is a tag, the keeper's id and an Ed25519 public key, and the
//! verifier trusts exactly the keys it issued.

use std::collections::HashMap;
use std::io;
use std::sync::Mutex;

use logkeeper_contract::next::log::identity::{
    ED25519, IdentitySignature, IdentitySigner, IdentityVerifier,
};
use logkeeper_contract::next::log::{CellId, KeeperId, PoolId, SignKind, Signer, verify_signature};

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

/// A keeper's or node's test identity, from [`TestIdentities::issue`].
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

    /// A trusted node identity for `node` in `{cell, pool}`.
    pub fn issue_node(&self, node: KeeperId, cell: CellId, pool: PoolId) -> TestIdentity {
        let identity = Self::untrusted(node, 0x4e);
        self.nodes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(node, (identity.signer.public_key(), cell, pool));
        identity
    }

    /// An identity naming `keeper` that this verifier did not issue (a forger's).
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

    fn sign(&self, kind: SignKind, bytes: &[u8]) -> io::Result<IdentitySignature> {
        let mut certificate = TEST_CERT.to_vec();
        certificate.extend_from_slice(&self.keeper.0.to_be_bytes());
        certificate.extend_from_slice(&self.signer.public_key());
        Ok(IdentitySignature {
            chain: vec![certificate],
            scheme: ED25519,
            signature: self.signer.sign(kind, bytes).to_vec(),
        })
    }
}

fn test_signed(
    kind: SignKind,
    bytes: &[u8],
    signature: &IdentitySignature,
) -> Option<(KeeperId, [u8; 32])> {
    let rest = signature.chain.first()?.strip_prefix(TEST_CERT)?;
    let (named, key) = rest.split_at(16.min(rest.len()));
    let named = <[u8; 16]>::try_from(named).ok()?;
    let key = <[u8; 32]>::try_from(key).ok()?;
    let sig = <[u8; 64]>::try_from(signature.signature.as_slice()).ok()?;
    (signature.scheme == ED25519 && verify_signature(&key, kind, bytes, &sig))
        .then_some((KeeperId(u128::from_be_bytes(named)), key))
}

impl IdentityVerifier for TestIdentities {
    fn verify_node(
        &self,
        node: KeeperId,
        cell: &CellId,
        pool: &PoolId,
        _at_ms: u64,
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        test_signed(kind, bytes, signature).is_some_and(|(named, key)| {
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
        kind: SignKind,
        bytes: &[u8],
        signature: &IdentitySignature,
    ) -> bool {
        test_signed(kind, bytes, signature).is_some_and(|(named, key)| {
            named == keeper
                && self
                    .trusted
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&keeper)
                    .is_some_and(|keys| keys.contains(&key))
        })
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
        let signature = one.sign(SignKind::Fenced, b"m").unwrap();
        let (again, rest) = {
            let mut out = Vec::new();
            signature.put(&mut out);
            let (again, rest) = IdentitySignature::take(&out).unwrap();
            (again, rest.len())
        };
        assert_eq!((again.clone(), rest), (signature.clone(), 0));
        assert!(identities.verify_identity(KeeperId(1), 0, SignKind::Fenced, b"m", &signature));
        assert!(!identities.verify_identity(
            KeeperId(1),
            0,
            SignKind::Attestation,
            b"m",
            &signature
        ));
        assert!(!identities.verify_identity(KeeperId(2), 0, SignKind::Fenced, b"m", &signature));
        let forged = TestIdentities::untrusted(KeeperId(2), 9)
            .sign(SignKind::Fenced, b"m")
            .unwrap();
        assert!(!identities.verify_identity(KeeperId(2), 0, SignKind::Fenced, b"m", &forged));
        let claimed = identities
            .issue(KeeperId(3))
            .claiming(KeeperId(2))
            .sign(SignKind::Fenced, b"m")
            .unwrap();
        assert!(!identities.verify_identity(KeeperId(2), 0, SignKind::Fenced, b"m", &claimed));
        // A node identity verifies only as that node, in its scope.
        let (cell, pool) = (CellId::new("c").unwrap(), PoolId::new("p").unwrap());
        let node = identities
            .issue_node(KeeperId(9), cell.clone(), pool.clone())
            .sign(SignKind::Attestation, b"m")
            .unwrap();
        assert!(identities.verify_node(
            KeeperId(9),
            &cell,
            &pool,
            0,
            SignKind::Attestation,
            b"m",
            &node
        ));
        let other = PoolId::new("q").unwrap();
        assert!(!identities.verify_node(
            KeeperId(9),
            &cell,
            &other,
            0,
            SignKind::Attestation,
            b"m",
            &node
        ));
        assert!(!identities.verify_identity(
            KeeperId(9),
            0,
            SignKind::Attestation,
            b"m",
            &node
        ));
        let keeper = identities
            .issue(KeeperId(1))
            .sign(SignKind::Attestation, b"m")
            .unwrap();
        assert!(!identities.verify_node(
            KeeperId(1),
            &cell,
            &pool,
            0,
            SignKind::Attestation,
            b"m",
            &keeper
        ));
    }
}
