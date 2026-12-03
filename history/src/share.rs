//! Keeper signing keys and round shares.
//!
//! A keeper signs one Merkle root per WAL round over the committed statements
//! of that round (`attest::sign_round`). A share is that signature plus one
//! statement's path; a certificate (`attest::Certificate`) is shares over one
//! statement from a majority of the segment's ensemble.

use ring::{
    rand::SystemRandom,
    signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey},
};

use crate::{Digest, KeeperId, ProofError};

/// Distinct signers a certificate of a data segment needs: a majority of
/// its `DATA_VOTERS = 3` members.
pub const CERTIFICATE_SIGNERS: usize = 2;

/// One keeper's round signature plus the path of one statement in that round.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Share {
    pub keeper: KeeperId,
    pub round_size: u32,
    pub index: u32,
    pub path: Vec<Digest>,
    pub signature: [u8; 64],
}

/// Whether `signature` is `key`'s Ed25519 signature of `message`.
pub fn verify_signature(key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    UnparsedPublicKey::new(&ED25519, key)
        .verify(message, signature)
        .is_ok()
}

/// A keeper's private history key.
pub struct Signer(Ed25519KeyPair);

impl Signer {
    /// Parses a PKCS#8 v1 or v2 Ed25519 private key.
    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, ProofError> {
        Ed25519KeyPair::from_pkcs8_maybe_unchecked(pkcs8)
            .map(Self)
            .map_err(|_| ProofError::Encoding)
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
