//! Statements, round signatures, shares and certificates (section 4.4).
//!
//! A keeper signs one Merkle root per WAL round over the committed statements
//! of that round. A share is that signature plus one statement's path, and a
//! certificate is shares over one statement from a majority of an ensemble.

use ring::{
    rand::SystemRandom,
    signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey},
};

use crate::{
    Digest, Ensemble, KeeperId, LinkIndex, Member, ProofError, StreamId,
    encoding::{MAX_PATH, Take, put_path, put_u32, put_u64, put_u128},
    merkle,
};

const HEAD: &[u8] = b"logkeeper/head\0";
const LINK_COMMIT: &[u8] = b"logkeeper/link-commit\0";
const ADMISSION: &[u8] = b"logkeeper/admission\0";
const ROUND: &[u8] = b"logkeeper/round\0";

/// Distinct signers a certificate needs: a majority of an ensemble of three.
pub const CERTIFICATE_SIGNERS: usize = 2;

/// A committed prefix: the stream's leaves `1..=size` have root `root`, and
/// the committed chain head is link `link` with digest `digest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TreeHead {
    pub stream: StreamId,
    pub size: u64,
    pub root: Digest,
    pub link: LinkIndex,
    pub digest: Digest,
}

/// One fact a keeper signs in a round.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Statement {
    /// The keeper's committed `(head, chain_head)`.
    Head(TreeHead),
    /// The link with this digest committed.
    Link(Digest),
    /// A learner holds the full history after the link with digest `previous`.
    Admission { previous: Digest, member: Member },
}

impl Statement {
    pub fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Head(head) => {
                let mut out = HEAD.to_vec();
                put_u128(&mut out, head.stream.0);
                put_u64(&mut out, head.size);
                out.extend_from_slice(&head.root);
                put_u64(&mut out, head.link.0);
                out.extend_from_slice(&head.digest);
                out
            }
            Self::Link(digest) => [LINK_COMMIT, digest].concat(),
            Self::Admission { previous, member } => {
                let mut out = ADMISSION.to_vec();
                out.extend_from_slice(previous);
                member.put(&mut out);
                out
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(bytes);
        let statement = if bytes.starts_with(HEAD) {
            input.expect(HEAD)?;
            Self::Head(TreeHead {
                stream: StreamId(input.u128()?),
                size: input.u64()?,
                root: input.array()?,
                link: LinkIndex(input.u64()?),
                digest: input.array()?,
            })
        } else if bytes.starts_with(LINK_COMMIT) {
            input.expect(LINK_COMMIT)?;
            Self::Link(input.array()?)
        } else {
            input.expect(ADMISSION)?;
            Self::Admission {
                previous: input.array()?,
                member: Member::take(&mut input)?,
            }
        };
        input.finish()?;
        Ok(statement)
    }

    /// The statement's leaf hash in its round tree.
    pub fn leaf_hash(&self) -> Digest {
        merkle::leaf_hash(&self.bytes())
    }

    pub fn head(&self) -> Option<&TreeHead> {
        match self {
            Self::Head(head) => Some(head),
            _ => None,
        }
    }
}

fn round_message(keeper: KeeperId, round_size: u32, root: &Digest) -> Vec<u8> {
    let mut out = ROUND.to_vec();
    put_u128(&mut out, keeper.0);
    put_u32(&mut out, round_size);
    out.extend_from_slice(root);
    out
}

/// One keeper's round signature plus the path of one statement in that round.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Share {
    pub keeper: KeeperId,
    pub round_size: u32,
    pub index: u32,
    pub path: Vec<Digest>,
    pub signature: [u8; 64],
}

impl Share {
    /// Recomputes the round root from `statement`, then checks the signature with `key`.
    pub fn verify(&self, statement: &Statement, key: &[u8; 32]) -> Result<(), ProofError> {
        if self.index >= self.round_size || self.path.len() > MAX_PATH {
            return Err(ProofError::Share);
        }
        let root = merkle::root_from_path(
            u64::from(self.index) + 1,
            statement.leaf_hash(),
            u64::from(self.round_size),
            &self.path,
        )
        .map_err(|_| ProofError::Share)?;
        UnparsedPublicKey::new(&ED25519, key)
            .verify(
                &round_message(self.keeper, self.round_size, &root),
                &self.signature,
            )
            .map_err(|_| ProofError::Share)
    }

    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        put_u128(out, self.keeper.0);
        put_u32(out, self.round_size);
        put_u32(out, self.index);
        put_path(out, &self.path);
        out.extend_from_slice(&self.signature);
    }

    pub(crate) fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            keeper: KeeperId(input.u128()?),
            round_size: input.u32()?,
            index: input.u32()?,
            path: input.path()?,
            signature: input.array()?,
        })
    }
}

/// Signs one round: the keeper's signature over the root of `statements`,
/// in the given order, and one share per statement in that order.
pub fn sign_round(signer: &Signer, keeper: KeeperId, statements: &[Statement]) -> Vec<Share> {
    let hashes: Vec<Digest> = statements.iter().map(Statement::leaf_hash).collect();
    let round_size: u32 = hashes
        .len()
        .try_into()
        .expect("a round fits u32 statements");
    let signature = signer.sign(&round_message(keeper, round_size, &merkle::root(&hashes)));
    (0..hashes.len())
        .map(|index| Share {
            keeper,
            round_size,
            index: index as u32,
            path: merkle::path(&hashes, index),
            signature,
        })
        .collect()
}

/// Shares over one statement from a majority of the ensemble that governs it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Certificate {
    pub statement: Statement,
    pub shares: Vec<Share>,
}

impl Certificate {
    /// At least two shares from distinct members of `ensemble`, each verifying
    /// under that member's key. Any other share rejects the certificate.
    pub fn verify(&self, ensemble: &Ensemble) -> Result<(), ProofError> {
        verify_shares(&self.statement, &self.shares, ensemble)
    }

    /// The canonical certificate encoding used inside a proof.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.put(&mut out);
        out
    }

    pub(crate) fn put(&self, out: &mut Vec<u8>) {
        crate::encoding::put_long(out, &self.statement.bytes());
        put_shares(out, &self.shares);
    }

    pub(crate) fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            statement: Statement::decode(input.long()?)?,
            shares: take_shares(input)?,
        })
    }
}

pub(crate) fn verify_shares(
    statement: &Statement,
    shares: &[Share],
    ensemble: &Ensemble,
) -> Result<(), ProofError> {
    if shares.len() < CERTIFICATE_SIGNERS {
        return Err(ProofError::Certificate);
    }
    for (index, share) in shares.iter().enumerate() {
        if shares[..index]
            .iter()
            .any(|other| other.keeper == share.keeper)
        {
            return Err(ProofError::Certificate);
        }
        let member = ensemble
            .iter()
            .find(|member| member.keeper == share.keeper)
            .ok_or(ProofError::Certificate)?;
        share.verify(statement, &member.key)?;
    }
    Ok(())
}

/// Most shares in one certificate: one per member of an ensemble.
const MAX_SHARES: usize = 3;

pub(crate) fn put_shares(out: &mut Vec<u8>, shares: &[Share]) {
    crate::encoding::put_u8(out, shares.len().try_into().expect("shares fit u8"));
    for share in shares {
        share.put(out);
    }
}

pub(crate) fn take_shares(input: &mut Take<'_>) -> Result<Vec<Share>, ProofError> {
    let len = input.u8()? as usize;
    if len > MAX_SHARES {
        return Err(ProofError::Encoding);
    }
    (0..len).map(|_| Share::take(input)).collect()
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
