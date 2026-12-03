//! Ed25519 keys. A writer's segment key signs its batch seals; a keeper's
//! fence key signs its fence replies (`SignedFenced`).

use ring::{
    rand::SystemRandom,
    signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey},
};

/// Whether `signature` is `key`'s Ed25519 signature of `message`.
pub fn verify_signature(key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    UnparsedPublicKey::new(&ED25519, key)
        .verify(message, signature)
        .is_ok()
}

/// A private Ed25519 key: a writer's segment key, or a keeper's fence key.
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

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.0
            .sign(message)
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

/// A keeper's deterministic fence key for tests and in-memory worlds (the
/// reference log, in-process keepers). Never use it for a real keeper.
pub fn test_fence_signer(keeper: super::KeeperId) -> Signer {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"logkeeper/test-fence-key\0");
    hasher.update(keeper.0.to_be_bytes());
    Signer::from_seed(&hasher.finalize().into())
}
