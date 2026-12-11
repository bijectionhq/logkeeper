//! One signing operation (`IDEAL.md` §0.3 item 2): every signature takes a
//! closed [`SignKind`] enum, and each kind maps to one domain-separated
//! context string `"logkeeper/<kind>/v<n>\0"` (`v2` for `Batch` since HEADS-v1, `v1` for the rest).
//!
//! Two keys exist:
//! - the segment writer key ([`Signer`], Ed25519), for [`SignKind::Batch`] and
//!   [`SignKind::Checkpoint`];
//! - the node/keeper CA identity key ([`crate::IdentitySigner`]),
//!   for [`SignKind::Fenced`], [`SignKind::Attestation`], [`SignKind::View`] and
//!   [`SignKind::Witness`].

use std::fmt;

use ed25519_dalek::Signer as _;
use ed25519_dalek::pkcs8::DecodePrivateKey;
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{ED25519, UnparsedPublicKey},
};
use zeroize::Zeroize;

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
    /// A keeper’s signed pool directory delta and optional snapshot.
    View,
}

impl SignKind {
    /// The unique NUL-terminated context prefix `"logkeeper/<kind>/v<n>\0"`.
    pub const fn context(self) -> &'static [u8] {
        match self {
            // HEADS-v1: batch/v3 signs the ciphertext chain and plaintext root.
            Self::Batch => b"logkeeper/batch/v3\0",
            Self::Checkpoint => b"logkeeper/checkpoint/v1\0",
            Self::Fenced => b"logkeeper/fenced/v1\0",
            Self::Attestation => b"logkeeper/attestation/v1\0",
            Self::Witness => b"logkeeper/witness/v1\0",
            Self::View => b"logkeeper/view/v1\0",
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

/// A private Ed25519 key, zeroized on drop: the segment writer key
/// (`SignKind::Batch`, `SignKind::Checkpoint`).
///
/// Signing uses `ed25519-dalek` (its `SigningKey` is `ZeroizeOnDrop`);
/// verification ([`verify_signature`]) stays on `ring`. Ed25519 signatures
/// are deterministic and standard (RFC 8032), so the bytes on the wire and
/// at rest are those `ring` produced (API-v1 §2.5, OQ-5).
pub struct Signer(ed25519_dalek::SigningKey);

/// `Signer` holds only a `SigningKey`, which zeroizes itself on drop.
impl zeroize::ZeroizeOnDrop for Signer {}

impl Signer {
    /// Parses a PKCS#8 v1 or v2 Ed25519 private key.
    pub fn from_pkcs8(pkcs8: &[u8]) -> Option<Self> {
        ed25519_dalek::SigningKey::from_pkcs8_der(pkcs8)
            .ok()
            .map(Self)
    }

    /// The key of a 32-byte Ed25519 seed.
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        Self(ed25519_dalek::SigningKey::from_bytes(seed))
    }

    /// A fresh key from the system random source. Its seed is zeroized
    /// once the key holds it; no PKCS#8 copy is made.
    pub fn generate() -> crate::ReadResult<Self> {
        let mut seed = [0u8; 32];
        SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| crate::Refusal::Unreachable)?;
        let signer = Self::from_seed(&seed);
        seed.zeroize();
        Ok(signer)
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    /// Signs `(kind, bytes)` under `kind.context()`.
    pub fn sign(&self, kind: SignKind, bytes: &[u8]) -> [u8; 64] {
        self.0.sign(&signed_bytes(kind, bytes)).to_bytes()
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

    const KINDS: [SignKind; 6] = [
        SignKind::Batch,
        SignKind::Checkpoint,
        SignKind::Fenced,
        SignKind::Attestation,
        SignKind::Witness,
        SignKind::View,
    ];

    /// The design partner's condition: the wire bytes are unchanged. For a
    /// fixed key and message, the dalek signature is byte-identical to the
    /// one `ring` produced before this change, and the public keys agree.
    #[test]
    fn a_dalek_signature_is_byte_identical_to_ring() {
        use ring::signature::{Ed25519KeyPair, KeyPair};
        for seed in [[0u8; 32], [7; 32], [0xa5; 32]] {
            let ring_key = Ed25519KeyPair::from_seed_unchecked(&seed).unwrap();
            let signer = Signer::from_seed(&seed);
            assert_eq!(
                signer.public_key().as_slice(),
                ring_key.public_key().as_ref()
            );
            for kind in KINDS {
                for message in [&b""[..], &b"payload"[..], &[0xff; 300][..]] {
                    let ring_signature = ring_key.sign(&signed_bytes(kind, message));
                    assert_eq!(
                        signer.sign(kind, message).as_slice(),
                        ring_signature.as_ref()
                    );
                }
            }
        }
    }

    #[test]
    fn a_dalek_signature_verifies_under_ring_for_every_kind() {
        let signer = Signer::generate().unwrap();
        let key = signer.public_key();
        for kind in KINDS {
            let signature = signer.sign(kind, b"payload");
            assert!(verify_signature(&key, kind, b"payload", &signature));
            assert!(!verify_signature(&key, kind, b"payloae", &signature));
        }
        // A PKCS#8 document from ring parses to the same key.
        let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let parsed = Signer::from_pkcs8(pkcs8.as_ref()).unwrap();
        let ring_key = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        use ring::signature::KeyPair;
        assert_eq!(
            parsed.public_key().as_slice(),
            ring_key.public_key().as_ref()
        );
    }

    /// Dropping a signer zeroizes its key: a compile-time bound.
    #[test]
    fn a_signer_is_zeroize_on_drop() {
        fn zod<T: zeroize::ZeroizeOnDrop>() {}
        zod::<ed25519_dalek::SigningKey>();
        zod::<Signer>();
    }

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
            SignKind::View,
        ];
        for (i, &a) in kinds.iter().enumerate() {
            assert!(a.context().starts_with(b"logkeeper/"));
            let version: &[u8] = if a == SignKind::Batch {
                b"/v3\0"
            } else {
                b"/v1\0"
            };
            assert!(a.context().ends_with(version));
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
