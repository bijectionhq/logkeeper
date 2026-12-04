//! One signing operation (`IDEAL.md` §0.3 item 2): every signature takes a
//! closed [`SignKind`] enum, and each kind maps to one domain-separated
//! context string `"logkeeper/<kind>/v1\0"`.
//!
//! Two keys exist:
//! - the segment writer key ([`Signer`], Ed25519), for [`SignKind::Batch`] and
//!   [`SignKind::Checkpoint`];
//! - the node/keeper CA identity key ([`crate::IdentitySigner`]),
//!   for [`SignKind::Fenced`], [`SignKind::Attestation`] and
//!   [`SignKind::Witness`].

use std::fmt;

use ring::{
    rand::SystemRandom,
    signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey},
};

/// Closed enum of every signature kind in Logkeeper (`IDEAL.md` §0.3 item 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SignKind {
    /// Segment writer's batch or beacon seal (`BatchSeal`).
    Batch,
    /// Segment writer's checkpoint seal (`CheckpointEvidence::Committed`).
    Checkpoint,
    /// Keeper's CA-identity fence reply (`SignedFenced`).
    Fenced,
    /// Node's CA-identity attestation.
    Attestation,
    /// Keeper's CA-identity clock reading (`SignedWitness`).
    Witness,
}

impl SignKind {
    /// The unique NUL-terminated context prefix `"logkeeper/<kind>/v1\0"`.
    pub const fn context(self) -> &'static [u8] {
        match self {
            Self::Batch => b"logkeeper/batch/v1\0",
            Self::Checkpoint => b"logkeeper/checkpoint/v1\0",
            Self::Fenced => b"logkeeper/fenced/v1\0",
            Self::Attestation => b"logkeeper/attestation/v1\0",
            Self::Witness => b"logkeeper/witness/v1\0",
        }
    }
}

/// `kind.context() ‖ bytes`: the exact byte sequence signed and verified.
pub fn signed_bytes(kind: SignKind, bytes: &[u8]) -> Vec<u8> {
    let context = kind.context();
    let mut out = Vec::with_capacity(context.len() + bytes.len());
    out.extend_from_slice(context);
    out.extend_from_slice(bytes);
    out
}

/// Whether `signature` is `key`'s Ed25519 signature of `(kind, bytes)`.
pub fn verify_signature(
    key: &[u8; 32],
    kind: SignKind,
    bytes: &[u8],
    signature: &[u8; 64],
) -> bool {
    UnparsedPublicKey::new(&ED25519, key)
        .verify(&signed_bytes(kind, bytes), signature)
        .is_ok()
}

/// A private Ed25519 key: the segment writer key (`SignKind::Batch`,
/// `SignKind::Checkpoint`).
pub struct Signer(Ed25519KeyPair);

impl Signer {
    /// Parses a PKCS#8 v1 or v2 Ed25519 private key.
    pub fn from_pkcs8(pkcs8: &[u8]) -> Option<Self> {
        Ed25519KeyPair::from_pkcs8_maybe_unchecked(pkcs8)
            .ok()
            .map(Self)
    }

    /// The key of a 32-byte Ed25519 seed.
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self(Ed25519KeyPair::from_seed_unchecked(seed).expect("any 32-byte seed is a key"))
    }

    /// A fresh key and its PKCS#8 document.
    pub fn generate() -> (Self, Vec<u8>) {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .expect("the system random source works");
        let signer = Self::from_pkcs8(pkcs8.as_ref()).expect("a generated key parses");
        (signer, pkcs8.as_ref().to_vec())
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.0
            .public_key()
            .as_ref()
            .try_into()
            .expect("an Ed25519 public key is 32 bytes")
    }

    /// Signs `(kind, bytes)` under `kind.context()`.
    pub fn sign(&self, kind: SignKind, bytes: &[u8]) -> [u8; 64] {
        self.0
            .sign(&signed_bytes(kind, bytes))
            .as_ref()
            .try_into()
            .expect("an Ed25519 signature is 64 bytes")
    }
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Signer").field(&self.public_key()).finish()
    }
}

/// An Ed25519 signature.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Signature(pub [u8; 64]);

impl fmt::Debug for Signature {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Signature(")?;
        for byte in &self.0[..8] {
            write!(formatter, "{byte:02x}")?;
        }
        write!(formatter, "..)")
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Signature {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Signature {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let bytes: Vec<u8> = serde::Deserialize::deserialize(deserializer)?;
        let array: [u8; 64] = bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("a signature is 64 bytes"))?;
        Ok(Self(array))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_kinds_have_distinct_contexts_and_never_cross_verify() {
        let signer = Signer::from_seed(&[7; 32]);
        let key = signer.public_key();
        let kinds = [
            SignKind::Batch,
            SignKind::Checkpoint,
            SignKind::Fenced,
            SignKind::Attestation,
            SignKind::Witness,
        ];
        for (i, &a) in kinds.iter().enumerate() {
            assert!(a.context().starts_with(b"logkeeper/"));
            assert!(a.context().ends_with(b"/v1\0"));
            let sig = signer.sign(a, b"payload");
            assert!(verify_signature(&key, a, b"payload", &sig));
            for (j, &b) in kinds.iter().enumerate() {
                if i != j {
                    assert_ne!(a.context(), b.context());
                    assert!(!verify_signature(&key, b, b"payload", &sig));
                }
            }
        }
    }
}
